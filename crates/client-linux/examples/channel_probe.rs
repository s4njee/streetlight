//! What cpal sees of the default output, and which speaker a channel index plays on:
//! `channel_probe` lists the default output's channel counts; `channel_probe <n> <k>` plays a
//! second of tone on channel `k` of an `n`-channel stream.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

fn main() -> anyhow::Result<()> {
    let device = cpal::default_host().default_output_device().ok_or_else(|| anyhow::anyhow!("no output"))?;
    let args: Vec<usize> = std::env::args().skip(1).map(|a| a.parse()).collect::<Result<_, _>>()?;
    if args.is_empty() {
        let counts: std::collections::BTreeSet<u16> = device.supported_output_configs()?.map(|c| c.channels()).collect();
        println!("name {:?} default {:?} channel counts {counts:?}", device.name()?, device.default_output_config()?.channels());
        return Ok(());
    }
    let (n, k) = (args[0], args[1]);
    let config = cpal::StreamConfig { channels: n as u16, sample_rate: cpal::SampleRate(48_000), buffer_size: cpal::BufferSize::Default };
    let mut i = 0u64;
    let stream = device.build_output_stream(&config, move |out: &mut [f32], _| {
        for frame in out.chunks_exact_mut(n) {
            frame.fill(0.0);
            frame[k] = 0.5 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin();
            i += 1;
        }
    }, |e| eprintln!("{e}"), None)?;
    stream.play()?;
    std::thread::sleep(std::time::Duration::from_millis(1500));
    Ok(())
}
