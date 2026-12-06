use media_audio::{Audio, WavFormat};
use media_opus::{Channels, Decoder, Encoder, OpusDecoder, OpusEncoder};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    let audio = if args.len() > 1 {
        Audio::read_wav(std::fs::File::open(&args[1])?)?
    } else {
        Audio::new(48000, 2, (0..48000*6).flat_map(|n| {
            let t = n as f64 / 48000.0;
            let v = (1..=12).map(|h| (std::f64::consts::TAU * 137.0 * h as f64 * t).sin() / h as f64).sum::<f64>();
            let s = 0.1 * (std::f64::consts::PI * (t * 4.1).fract()).sin().powi(2) * v;
            [s,s]
        }).collect())?
    };
    eprintln!("input {:?}", audio.measure()?);
    let mut enc = OpusEncoder::new(Channels::Stereo, 128000)?;
    let mut dec = OpusDecoder::new(Channels::Stereo)?;
    let mut w = media_webm::Writer::audio(std::fs::File::create("probe.webm")?, media_webm::Opus { channels: 2, pre_skip: enc.head().pre_skip, input_sample_rate: 48000 })?;
    let mut samples = Vec::new();
    for (k, chunk) in audio.samples().chunks(1920).enumerate() {
        let mut pcm = [0.0_f32;1920];
        for (d,s) in pcm.iter_mut().zip(chunk) { *d = *s as f32; }
        let p = enc.encode(&pcm)?;
        w.opus_packet(k as u64 * 20, &p.data, 0)?;
        let frame = dec.decode(Some(&p.data))?;
        if enc.final_range() != dec.final_range() { eprintln!("RANGE {k} enc={} dec={} bytes={}", enc.final_range(), dec.final_range(), p.data.len()); }
        let peak = frame.pcm.iter().fold(0.0_f32, |a,b| a.max(b.abs()));
        if peak > 1.0 { eprintln!("{k} toc={} peak={peak}", p.data[0]); }
        samples.extend(frame.pcm.into_iter().map(f64::from));
    }
    w.finish()?;
    let output = Audio::new(48000, 2, samples)?;
    eprintln!("output {:?}", output.measure()?);
    output.write_wav(std::io::BufWriter::new(std::fs::File::create("probe.wav")?), WavFormat::Float32)?;
    Ok(())
}
