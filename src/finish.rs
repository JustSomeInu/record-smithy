//! What happens after a clip was saved, if the user asked for it: a sound, and putting the
//! computer to sleep after a countdown. (Opening the folder is [`crate::recent::reveal`].)

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

/// Time to change one's mind before the computer sleeps.
pub const SLEEP_DELAY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepStep {
    /// Whole seconds left.
    Wait(u32),
    /// Something else has begun: do not sleep.
    Drop,
    Sleep,
}

/// What to do `since` the clip was saved. `idle` is false once anything new was started; a clip
/// waiting to be saved counts too.
pub fn sleep_step(since: Duration, idle: bool) -> SleepStep {
    match SLEEP_DELAY.checked_sub(since) {
        _ if !idle => SleepStep::Drop,
        Some(left) if !left.is_zero() => SleepStep::Wait(left.as_millis().div_ceil(1000) as u32),
        _ => SleepStep::Sleep,
    }
}

/// Two short, soft notes as mono samples.
fn chime(rate: u32) -> Vec<f32> {
    const NOTE: f32 = 0.16;
    let note = |hz: f32| {
        (0..(rate as f32 * NOTE) as u32).map(move |i| {
            let t = i as f32 / rate as f32;
            // Quick fade in, slow fade out: no clicks at either end.
            let volume = (t / 0.01).min(1.0) * (1.0 - t / NOTE).powi(2);
            (t * hz * std::f32::consts::TAU).sin() * volume * 0.25
        })
    };
    note(660.0).chain(note(880.0)).collect()
}

/// Play the chime on the default output. Blocks until it is over, so call it on a worker.
pub fn play_chime() -> Result<()> {
    let device = cpal::default_host().default_output_device().context("no sound output found")?;
    let config = device.default_output_config().context("reading the sound output format")?;
    let format = config.sample_format();
    let config: StreamConfig = config.into();
    let sound = chime(config.sample_rate);
    let length = Duration::from_secs_f32(sound.len() as f32 / config.sample_rate as f32);
    let stream = match format {
        SampleFormat::F32 => output::<f32>(&device, config, sound),
        SampleFormat::I16 => output::<i16>(&device, config, sound),
        SampleFormat::I32 => output::<i32>(&device, config, sound),
        SampleFormat::U16 => output::<u16>(&device, config, sound),
        SampleFormat::U8 => output::<u8>(&device, config, sound),
        other => bail!("unsupported sound output format {other}"),
    }?;
    stream.play().context("playing the sound")?;
    std::thread::sleep(length + Duration::from_millis(250));
    Ok(())
}

fn output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: StreamConfig,
    sound: Vec<f32>,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels.max(1));
    let mut samples = sound.into_iter();
    let fill = move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
        for frame in data.chunks_mut(channels) {
            frame.fill(T::from_sample(samples.next().unwrap_or(0.0)));
        }
    };
    Ok(device.build_output_stream(config, fill, |_| {}, None)?)
}

/// A countdown to sleep that is running.
pub struct SleepTimer(Instant);

impl SleepTimer {
    pub fn start() -> Self {
        Self(Instant::now())
    }
    pub fn step(&self, idle: bool) -> SleepStep {
        sleep_step(self.0.elapsed(), idle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sleeps_only_after_the_whole_countdown_and_when_nothing_new_began() {
        let at = |ms, idle| sleep_step(Duration::from_millis(ms), idle);
        assert_eq!(at(0, true), SleepStep::Wait(30));
        assert_eq!(at(29_001, true), SleepStep::Wait(1));
        assert_eq!(at(30_000, true), SleepStep::Sleep);
        assert_eq!(at(5_000, false), SleepStep::Drop);
        assert_eq!(at(30_000, false), SleepStep::Drop, "new work wins even at the last moment");
    }

    #[test]
    fn chime_is_short_soft_and_starts_and_ends_silent() {
        let s = chime(48_000);
        assert!(s.len() < 48_000 / 2);
        assert!(s.iter().all(|v| v.abs() < 0.26) && s.iter().any(|v| v.abs() > 0.1));
        assert!(s[0].abs() < 1e-3 && s.last().unwrap().abs() < 1e-3);
    }
}
