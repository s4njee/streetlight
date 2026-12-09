//! PCM capture from the default sink's monitor. Needs a running PipeWire session: `--ignored`.
use std::{sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::Duration};

#[test]
#[ignore]
fn pcm_capture_delivers_whole_stereo_frames() {
    let samples = Arc::new(AtomicUsize::new(0));
    let odd = Arc::new(AtomicUsize::new(0));
    let (s, o) = (samples.clone(), odd.clone());
    let capture = streetlight_host::audio::AudioCapture::start_pcm(move |chunk, _| {
        assert!(chunk.len() <= 8192);
        if chunk.len() % 2 != 0 { o.fetch_add(1, Ordering::Relaxed); }
        s.fetch_add(chunk.len(), Ordering::Relaxed);
    }).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    drop(capture);
    let got = samples.load(Ordering::Relaxed);
    // One second of 48 kHz stereo is 96,000 samples; allow for startup.
    assert!(got > 48_000, "only {got} samples in one second");
    assert_eq!(odd.load(Ordering::Relaxed), 0, "a chunk split a stereo frame");
}
