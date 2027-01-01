// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compares `splotdec` and `splotenc` with the Rust decoder and encoder that they use.
//!
//! ```text
//! measure <file.ivf> [--threads N] [--frame-delay N] [--rounds N] [--only PATH] [--encode N]
//! ```
//!
//! Each round runs all paths one after the other:
//!
//! - `direct`: the Rust decoder.
//! - `direct-copy`: the same with the copy of the visible samples that `splotdec` makes.
//! - `aligned`: `appsrc ! splotdec`, one temporal unit in each buffer.
//! - `fragmented`: `appsrc ! splotparse ! splotdec`, buffers of 4096 bytes.
//! - `slow-sink`: `aligned` with a sink that needs two picture periods for each picture.
//!
//! `burst` sends the units as fast as the path accepts them. `paced` sends each unit at its
//! timestamp, and the latency is the time from the timestamp of a picture to its arrival. The
//! checksums include the timestamps. The file must have one unit for each picture and at least one
//! picture in a second. Its time base is the duration of one picture, and the pictures have the
//! times 0, 1, 2 and so on. Other times give `direct` and `aligned` different checksums. 10-bit
//! monochrome video is not supported.
//!
//! `--encode N` encodes the first N pictures of an 8-bit 4:2:0 file with preset 10 instead:
//!
//! - `encode-direct`: the Rust encoder.
//! - `encode`: `appsrc ! splotenc`.
//! - `loop-direct`: the Rust encoder and the Rust decoder with the copy.
//! - `loop`: `appsrc ! splotenc ! splotdec`.

use gst::glib;
use gst::prelude::*;
use gst_video::prelude::*;
use splot_decode::{
    DataProps, Decoder, DecoderSettings, FrameDelay, Picture, PictureSamples, SendStatus,
    ThreadCount,
};
use splot_encode::{ChromaSamplePosition, Config, Encoder, Preset, RateControlMode, SourceFrame};
use splot_parser::UnitReader;
use splot_recon::PlaneId;
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const DECODE: &[&str] = &[
    "direct",
    "direct-copy",
    "aligned",
    "fragmented",
    "slow-sink",
];
const ENCODE: &[&str] = &["encode-direct", "encode", "loop-direct", "loop"];
const PLANES: [PlaneId; 3] = [PlaneId::Y, PlaneId::U, PlaneId::V];
const FRAGMENT: usize = 4096;

type Outcome<T> = Result<T, Box<dyn Error>>;

struct Options {
    /// The units in coding order, each with its timestamp in picture periods.
    units: Vec<(u64, Vec<u8>)>,
    /// The packed pictures that the encoder gets, with their timestamps.
    pictures: Vec<(u64, Vec<u8>)>,
    config: Config,
    period: Duration,
    decoder: DecoderSettings,
    /// `decoder` as the properties of `splotdec`.
    properties: String,
    /// Whether `splotdec` waits for the picture of each unit.
    waits: bool,
}

/// Gets the timestamp and the visible rows of each picture, or the bytes of each encoded unit. A
/// timed run has none.
type Visit = Box<dyn FnMut(&[u8]) + Send>;

struct Run {
    start: Instant,
    sent: usize,
    shown: Vec<Instant>,
    /// The largest number of inputs without an output.
    held: usize,
}

impl Run {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            sent: 0,
            shown: Vec::new(),
            held: 0,
        }
    }

    fn show(&mut self) {
        self.held = self.held.max(self.sent.saturating_sub(self.shown.len()));
        self.shown.push(Instant::now());
    }
}

fn main() -> Outcome<()> {
    let mut arguments = std::env::args().skip(1);
    let file = arguments.next().ok_or("give the path of an IVF file")?;
    let (mut threads, mut frame_delay, mut rounds, mut encode) = (0, 0, 5, 0);
    let mut only = None;
    while let Some(name) = arguments.next() {
        let value = arguments.next().ok_or(format!("{name} needs a value"))?;
        match name.as_str() {
            "--threads" => threads = value.parse()?,
            "--frame-delay" => frame_delay = value.parse()?,
            "--rounds" => rounds = value.parse()?,
            "--encode" => encode = value.parse()?,
            "--only" => only = Some(value),
            _ => return Err(format!("unknown option {name}").into()),
        }
    }
    let mut reader = UnitReader::new(std::fs::File::open(&file)?);
    let mut units = Vec::new();
    while let Some(unit) = reader.next_unit()? {
        let record = unit.record.ok_or("the input is not an IVF file")?;
        units.push((record.pts, unit.bytes.to_vec()));
    }
    let header = reader.ivf_header().ok_or("the input is not an IVF file")?;
    let (denominator, numerator) = (header.timebase_numerator, header.timebase_denominator);
    let last = units.iter().map(|(time, _)| *time).max();
    if numerator < denominator || last.is_none_or(|last| last >= units.len() as u64) {
        return Err("the time base is not the duration of one picture of at most a second".into());
    }

    let properties = format!("threads={threads} frame-delay={frame_delay}");
    let threads = ThreadCount::from_count_or_auto(threads);
    let delay = FrameDelay::from_count_or_auto(frame_delay);
    let mut options = Options {
        units,
        pictures: Vec::new(),
        config: Config::new(0, 0),
        period: Duration::from_secs(1) * denominator / numerator.max(1),
        decoder: DecoderSettings::default()
            .with_threads(threads)
            .with_frame_delay(delay),
        properties,
        waits: delay.resolve(threads.resolve()).get() == 1,
    };
    gst::init()?;
    gstsplot::plugin_register_static()?;
    println!(
        "{file}: {} units, {} bytes, {:.2} ms for each picture, {}, {}",
        options.units.len(),
        options
            .units
            .iter()
            .map(|(_, unit)| unit.len())
            .sum::<usize>(),
        options.period.as_secs_f64() * 1e3,
        options.properties,
        gst::version_string(),
    );
    if encode > 0 {
        load_pictures(&mut options, encode)?;
        options.config.frame_rate = (numerator, denominator);
        let delay = Encoder::new(options.config.clone())?.packet_delay();
        println!(
            "{} pictures for the encoder, {delay:?}",
            options.pictures.len()
        );
    }

    let mut paths = if encode > 0 { ENCODE } else { DECODE }.to_vec();
    paths.retain(|path| only.as_deref().is_none_or(|only| only == *path));
    for path in &paths {
        println!("sha256 {path:<13} {}", hash(&options, path)?);
    }
    // The encoder takes the pictures as fast as it can, also when it is slower than the stream.
    let modes = [("burst", false), ("paced", true)];
    for (mode, is_paced) in modes.into_iter().take(if encode > 0 { 1 } else { 2 }) {
        let mut runs: Vec<Vec<Run>> = paths.iter().map(|_| Vec::new()).collect();
        for _ in 0..rounds {
            for (path, runs) in paths.iter().zip(&mut runs) {
                runs.push(run(&options, path, is_paced, None)?);
            }
        }
        for (path, runs) in paths.iter().zip(&runs) {
            report(mode, path, runs, is_paced.then_some(options.period));
        }
    }
    Ok(())
}

/// Decodes the first `count` pictures for the encoder.
fn load_pictures(options: &mut Options, count: usize) -> Outcome<()> {
    let mut decoder = Decoder::new(DecoderSettings::default())?;
    let mut pictures = Vec::new();
    for (_, unit) in &options.units {
        while decoder.send_data(unit, DataProps::default())? == SendStatus::Full {
            pictures.extend(decoder.wait_picture()?);
        }
        if pictures.len() >= count {
            break;
        }
    }
    decoder.drain();
    while let Some(picture) = decoder.get_picture()? {
        pictures.push(picture);
    }
    for (index, picture) in (0..).zip(pictures.iter().take(count)) {
        let (width, height) = (picture.width(), picture.height());
        let mut data = Vec::new();
        copy(picture, &mut data);
        let is_eight = matches!(picture.plane(PlaneId::Y), Some(PictureSamples::Eight(_)));
        if !is_eight || data.len() != width * height * 3 / 2 || width % 8 != 0 {
            return Err("--encode needs 8-bit 4:2:0 video with a width that 8 divides".into());
        }
        if index == 0 {
            options.config = Config::new(width.try_into()?, height.try_into()?);
            // The defaults of `splotenc` and the colors of the caps in `pipeline`.
            let content = &mut options.config.content;
            content.color_primaries = 1;
            content.transfer_characteristics = 1;
            content.matrix_coefficients = 1;
            content.chroma_sample_position = Some(ChromaSamplePosition::Left);
            content.sample_aspect_ratio = Some((1, 1));
            content.timing_info = true;
            options.config.rate_control = RateControlMode::Crf { crf: 20 };
            options.config.preset = Preset::new(10)?;
        }
        if (width, height)
            != (
                options.config.width as usize,
                options.config.height as usize,
            )
        {
            return Err("--encode needs pictures of one size".into());
        }
        options.pictures.push((index, data));
    }
    Ok(())
}

fn report(mode: &str, path: &str, runs: &[Run], period: Option<Duration>) {
    let ms = |duration: Duration| duration.as_secs_f64() * 1e3;
    let (mut rates, mut first, mut latencies) = (Vec::new(), Vec::new(), Vec::new());
    for run in runs {
        let (Some(begin), Some(end)) = (run.shown.first(), run.shown.last()) else {
            continue;
        };
        #[expect(clippy::cast_precision_loss, reason = "small counts")]
        rates.push(run.shown.len() as f64 / (*end - run.start).as_secs_f64());
        first.push(ms(*begin - run.start));
        for (index, shown) in (0..).zip(&run.shown) {
            let due = run.start + period.unwrap_or_default() * index;
            latencies.push(ms(shown.saturating_duration_since(due)));
        }
    }
    let at = |values: &mut Vec<f64>, percent: usize| {
        values.sort_by(f64::total_cmp);
        let index = (values.len() * percent / 100).min(values.len().saturating_sub(1));
        values.get(index).copied().unwrap_or(f64::NAN)
    };
    print!(
        "{mode} {path:<13} pictures/s {:8.2} ({:.2}..{:.2})  first {:7.2} ms  held {:3}",
        at(&mut rates, 50),
        at(&mut rates, 0),
        at(&mut rates, 100),
        at(&mut first, 50),
        runs.iter().map(|run| run.held).max().unwrap_or_default(),
    );
    if period.is_some() {
        let [p50, p95, p99, max] = [50, 95, 99, 100].map(|percent| at(&mut latencies, percent));
        print!("  latency p50 {p50:7.2} p95 {p95:7.2} p99 {p99:7.2} max {max:7.2} ms");
    }
    println!();
}

/// The checksum of all outputs.
fn hash(options: &Options, path: &str) -> Outcome<String> {
    let sum = glib::Checksum::new(glib::ChecksumType::Sha256).ok_or("no SHA-256")?;
    let sum = Arc::new(Mutex::new(sum));
    let target = Arc::clone(&sum);
    let visit = move |bytes: &[u8]| lock(&target).update(bytes);
    run(options, path, false, Some(Box::new(visit)))?;
    let sum = Arc::into_inner(sum).ok_or("the pipeline still runs")?;
    let sum = sum.into_inner().unwrap_or_else(PoisonError::into_inner);
    Ok(sum.string().ok_or("no checksum")?)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn run(options: &Options, path: &str, is_paced: bool, visit: Option<Visit>) -> Outcome<Run> {
    match path {
        "direct" => decode(options, is_paced, Direct::new(options, false, visit)?),
        "direct-copy" => decode(options, is_paced, Direct::new(options, true, visit)?),
        "encode-direct" => encode(options, false, Direct::new(options, false, visit)?),
        "loop-direct" => encode(options, true, Direct::new(options, true, visit)?),
        _ => pipeline(options, path, is_paced, visit),
    }
}

/// Waits until `time` when the run has the rate of the stream.
fn wait(options: &Options, is_paced: bool, start: Instant, time: u64) {
    if is_paced && let Ok(time) = u32::try_from(time) {
        let time = start + options.period * time;
        std::thread::sleep(time.saturating_duration_since(Instant::now()));
    }
}

/// The Rust decoder, used in the same way as in `splotdec`.
struct Direct {
    decoder: Decoder,
    waits: bool,
    /// The copy of the last picture. It keeps its memory like a buffer of a pool.
    target: Option<Vec<u8>>,
    visit: Option<Visit>,
    run: Run,
}

impl Direct {
    fn new(options: &Options, is_copied: bool, visit: Option<Visit>) -> Outcome<Self> {
        Ok(Self {
            decoder: Decoder::new(options.decoder)?,
            waits: options.waits,
            target: is_copied.then(Vec::new),
            visit,
            run: Run::new(),
        })
    }

    fn send(&mut self, unit: &[u8]) -> Outcome<()> {
        let mut is_sent = false;
        loop {
            if !is_sent {
                let status = self.decoder.send_data(unit, DataProps::default())?;
                is_sent = status == SendStatus::Accepted;
            }
            let picture = if is_sent && self.waits {
                self.decoder.wait_picture()?
            } else {
                self.decoder.get_picture()?
            };
            match picture {
                Some(picture) => self.show(&picture),
                None if is_sent => return Ok(()),
                None => {}
            }
        }
    }

    fn finish(mut self) -> Outcome<Run> {
        self.decoder.drain();
        while let Some(picture) = self.decoder.get_picture()? {
            self.show(&picture);
        }
        Ok(self.run)
    }

    fn show(&mut self, picture: &Picture) {
        if let Some(target) = &mut self.target {
            copy(picture, target);
        }
        if let Some(visit) = &mut self.visit {
            visit(&(self.run.shown.len() as u64).to_le_bytes());
            if let Some(frame) = picture.decoded_frame() {
                frame.for_each_visible_byte_chunk(picture.simd_backend(), visit);
            }
        }
        self.run.show();
    }
}

fn decode(options: &Options, is_paced: bool, mut direct: Direct) -> Outcome<Run> {
    for (time, unit) in &options.units {
        wait(options, is_paced, direct.run.start, *time);
        direct.run.sent += 1;
        direct.send(unit)?;
    }
    direct.finish()
}

fn encode(options: &Options, is_decoded: bool, mut direct: Direct) -> Outcome<Run> {
    let config = &options.config;
    let mut encoder = Encoder::new(config.clone())?;
    let receive = |encoder: &mut Encoder, direct: &mut Direct| -> Outcome<()> {
        while let Some(packet) = encoder.receive_packet()? {
            if is_decoded {
                direct.send(&packet.data)?;
                continue;
            }
            if let Some(visit) = &mut direct.visit {
                visit(&packet.data);
            }
            direct.run.show();
        }
        Ok(())
    };
    let size = config.width as usize * config.height as usize;
    for (time, picture) in &options.pictures {
        direct.run.sent += 1;
        // `splotenc` makes the same conversion.
        let (luma, chroma) = picture.split_at(size);
        let (u, v) = chroma.split_at(size / 4);
        let planes = [luma, u, v].map(|plane| plane.iter().copied().map(u16::from).collect());
        encoder.send_frame(SourceFrame::new(config, *time, planes)?)?;
        receive(&mut encoder, &mut direct)?;
    }
    encoder.flush()?;
    receive(&mut encoder, &mut direct)?;
    direct.finish()
}

/// Copies the visible samples into `target`.
fn copy(picture: &Picture, target: &mut Vec<u8>) {
    target.clear();
    for plane in PLANES {
        match picture.plane(plane) {
            Some(PictureSamples::Eight(samples)) => {
                for row in samples.visible_rows() {
                    target.extend_from_slice(row);
                }
            }
            Some(PictureSamples::Ten(samples)) => {
                for row in samples.visible_rows() {
                    let start = target.len();
                    target.resize(start + row.len() * 2, 0);
                    let bytes = target.get_mut(start..).unwrap_or_default();
                    for (bytes, sample) in bytes.as_chunks_mut().0.iter_mut().zip(row) {
                        *bytes = sample.to_le_bytes();
                    }
                }
            }
            None => {}
        }
    }
}

fn pipeline(
    options: &Options,
    path: &str,
    is_paced: bool,
    mut visit: Option<Visit>,
) -> Outcome<Run> {
    let delay = match path {
        "slow-sink" => options.period * 2,
        _ => Duration::ZERO,
    };
    let decoder = format!("splotdec {}", options.properties);
    let units = "video/x-av2,stream-format=annexb,framerate=1000/1,alignment";
    let (width, height) = (options.config.width, options.config.height);
    let (numerator, denominator) = options.config.frame_rate;
    let pictures = format!(
        "video/x-raw,format=I420,width={width},height={height},colorimetry=bt709,chroma-site=mpeg2,\
         framerate={numerator}/{denominator} ! splotenc preset=10"
    );
    let (elements, inputs, size) = match path {
        "encode" => (pictures, &options.pictures, usize::MAX),
        "loop" => (
            format!("{pictures} ! {decoder}"),
            &options.pictures,
            usize::MAX,
        ),
        "fragmented" => {
            let elements = format!("{units}=none ! splotparse ! {decoder}");
            (elements, &options.units, FRAGMENT)
        }
        _ => (
            format!("{units}=tu ! {decoder}"),
            &options.units,
            usize::MAX,
        ),
    };
    let pipeline = gst::parse::launch(&format!(
        "appsrc name=src format=time block=true max-buffers=2 max-bytes=0 caps={elements} \
         ! appsink name=sink sync=false",
    ))?;
    let pipeline = pipeline.downcast::<gst::Pipeline>();
    let pipeline = pipeline.map_err(|_| "no pipeline")?;
    let source = pipeline.by_name("src").and_downcast::<gst_app::AppSrc>();
    let source = source.ok_or("no source")?;
    let sink = pipeline.by_name("sink").and_downcast::<gst_app::AppSink>();
    let sink = sink.ok_or("no sink")?;

    let run = Arc::new(Mutex::new(Run::new()));
    let output = Arc::clone(&run);
    let callbacks = gst_app::AppSinkCallbacks::builder().new_sample(move |sink| {
        let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
        if let Some(visit) = &mut visit {
            show(&sample, visit).ok_or(gst::FlowError::Error)?;
        }
        lock(&output).show();
        std::thread::sleep(delay);
        Ok(gst::FlowSuccess::Ok)
    });
    sink.set_callbacks(callbacks.build());
    let bus = pipeline.bus().ok_or("no bus")?;
    let mut last = None;
    let inputs: Vec<(u64, Vec<gst::Buffer>)> = inputs
        .iter()
        .map(|(time, data)| {
            // Only the first unit of a record has a timestamp, as in the output of `splotparse`.
            let is_first = last.replace(time) != Some(time);
            let buffers = data.chunks(size).map(|part| {
                let mut buffer = gst::Buffer::from_slice(part.to_vec());
                if is_first && let Some(buffer) = buffer.get_mut() {
                    // One picture period is one millisecond in the pipeline.
                    buffer.set_pts(gst::ClockTime::from_mseconds(*time));
                }
                buffer
            });
            (*time, buffers.collect())
        })
        .collect();

    pipeline.set_state(gst::State::Playing)?;
    let start = Instant::now();
    lock(&run).start = start;
    let end = std::thread::scope(|scope| {
        scope.spawn(|| {
            for (time, buffers) in inputs {
                wait(options, is_paced, start, time);
                lock(&run).sent += 1;
                for buffer in buffers {
                    // The bus has the reason when the pipeline takes no more input.
                    if source.push_buffer(buffer).is_err() {
                        return;
                    }
                }
            }
            let _ = source.end_of_stream();
        });
        let end = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(600),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        // This also releases the thread above.
        pipeline.set_state(gst::State::Null).map(|_| end)
    })?;
    match end.as_ref().map(|message| message.view()) {
        Some(gst::MessageView::Eos(_)) => {}
        Some(gst::MessageView::Error(error)) => {
            return Err(format!("{path}: {} {:?}", error.error(), error.debug()).into());
        }
        _ => return Err(format!("{path}: the pipeline does not end").into()),
    }
    // The callback holds the other reference.
    sink.set_callbacks(gst_app::AppSinkCallbacks::builder().build());
    let run = Arc::into_inner(run).ok_or("the pipeline still runs")?;
    Ok(run.into_inner().unwrap_or_else(PoisonError::into_inner))
}

fn show(sample: &gst::Sample, visit: &mut Visit) -> Option<()> {
    let buffer = sample.buffer()?;
    if sample.caps()?.structure(0)?.name() == "video/x-av2" {
        visit(&buffer.map_readable().ok()?);
        return Some(());
    }
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
    visit(&buffer.pts()?.mseconds().to_le_bytes());
    for plane in 0..frame.n_planes() {
        let stride = usize::try_from(*frame.plane_stride().get(plane as usize)?).ok()?;
        // A packed format has no size for one sample.
        let bytes = usize::try_from(frame.comp_pstride(plane)).ok()?;
        let bytes = std::num::NonZeroUsize::new(bytes)?.get() * frame.comp_width(plane) as usize;
        let rows = frame.plane_data(plane).ok()?.chunks(stride);
        for row in rows.take(frame.comp_height(plane) as usize) {
            visit(row.get(..bytes)?);
        }
    }
    Some(())
}
