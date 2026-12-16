// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compares `splotdec` with the Rust decoder that it uses.
//!
//! ```text
//! measure <file.ivf> [--threads N] [--frame-delay N] [--rounds N] [--only PATH]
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
//! checksums include the timestamps. The stream must have a constant frame rate.

use gst::glib;
use gst::prelude::*;
use gst_video::prelude::*;
use splot_decode::{
    DataProps, Decoder, DecoderSettings, FrameDelay, Picture, PictureSamples, SendStatus,
    ThreadCount,
};
use splot_parser::UnitReader;
use splot_recon::PlaneId;
use std::error::Error;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const PATHS: [&str; 5] = [
    "direct",
    "direct-copy",
    "aligned",
    "fragmented",
    "slow-sink",
];
const FRAGMENT: usize = 4096;

struct Options {
    /// The units in coding order, each with its timestamp in picture periods.
    units: Vec<(u64, Vec<u8>)>,
    period: Duration,
    threads: usize,
    frame_delay: usize,
}

/// Gets the timestamp and the visible rows of each picture. A timed run has none.
type Visit = Box<dyn FnMut(&[u8]) + Send>;

struct Run {
    start: Instant,
    sent: usize,
    shown: Vec<Instant>,
    /// The largest number of units without a picture.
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

fn main() -> Result<(), Box<dyn Error>> {
    let mut arguments = std::env::args().skip(1);
    let path = arguments.next().ok_or("give the path of an IVF file")?;
    let (mut threads, mut frame_delay, mut rounds) = (0, 0, 5);
    let mut only = None;
    while let Some(name) = arguments.next() {
        let value = arguments.next().ok_or(format!("{name} needs a value"))?;
        match name.as_str() {
            "--threads" => threads = value.parse()?,
            "--frame-delay" => frame_delay = value.parse()?,
            "--rounds" => rounds = value.parse()?,
            "--only" => only = Some(value),
            _ => return Err(format!("unknown option {name}").into()),
        }
    }
    let mut reader = UnitReader::new(std::fs::File::open(&path)?);
    let mut units = Vec::new();
    while let Some(unit) = reader.next_unit()? {
        let record = unit.record.ok_or("the input is not an IVF file")?;
        units.push((record.pts, unit.bytes.to_vec()));
    }
    let header = reader.ivf_header().ok_or("the input is not an IVF file")?;
    let options = Options {
        units,
        period: Duration::from_secs(1) * header.timebase_numerator
            / header.timebase_denominator.max(1),
        threads,
        frame_delay,
    };
    gst::init()?;
    gstsplot::plugin_register_static()?;

    println!(
        "{path}: {} units, {} bytes, {:.2} ms for each picture, threads {threads}, \
         frame delay {frame_delay}, {}",
        options.units.len(),
        options
            .units
            .iter()
            .map(|(_, unit)| unit.len())
            .sum::<usize>(),
        options.period.as_secs_f64() * 1e3,
        gst::version_string(),
    );
    let paths: Vec<_> = PATHS
        .into_iter()
        .filter(|path| only.as_deref().is_none_or(|only| only == *path))
        .collect();
    for path in &paths {
        println!("sha256 {path:<12} {}", hash(&options, path)?);
    }
    for (mode, is_paced) in [("burst", false), ("paced", true)] {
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
        "{mode} {path:<12} pictures/s {:8.2} ({:.2}..{:.2})  first {:7.2} ms  units held {:3}",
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

/// The checksum of the timestamps and the visible samples of all pictures.
fn hash(options: &Options, path: &str) -> Result<String, Box<dyn Error>> {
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

fn run(
    options: &Options,
    path: &str,
    is_paced: bool,
    visit: Option<Visit>,
) -> Result<Run, Box<dyn Error>> {
    match path {
        "direct" => direct(options, is_paced, false, visit),
        "direct-copy" => direct(options, is_paced, true, visit),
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

/// Uses the decoder in the same way as `splotdec`.
fn direct(
    options: &Options,
    is_paced: bool,
    is_copied: bool,
    mut visit: Option<Visit>,
) -> Result<Run, Box<dyn Error>> {
    let mut run = Run::new();
    let threads = ThreadCount::from_count_or_auto(options.threads);
    let frame_delay = FrameDelay::from_count_or_auto(options.frame_delay);
    let settings = DecoderSettings::default()
        .with_threads(threads)
        .with_frame_delay(frame_delay);
    let waits = frame_delay.resolve(threads.resolve()).get() == 1;
    let mut decoder = Decoder::new(settings)?;
    let mut target = Vec::new();
    let mut show = |run: &mut Run, picture: &Picture| {
        if is_copied {
            copy(picture, &mut target);
        }
        if let Some(visit) = &mut visit {
            visit(&(run.shown.len() as u64).to_le_bytes());
            if let Some(frame) = picture.decoded_frame() {
                frame.for_each_visible_byte_chunk(visit);
            }
        }
        run.show();
    };
    for (time, unit) in &options.units {
        wait(options, is_paced, run.start, *time);
        run.sent += 1;
        let mut is_sent = false;
        loop {
            if !is_sent {
                is_sent = decoder.send_data(unit, DataProps::default())? == SendStatus::Accepted;
            }
            let picture = if is_sent && waits {
                decoder.wait_picture()?
            } else {
                decoder.get_picture()?
            };
            match picture {
                Some(picture) => show(&mut run, &picture),
                None if is_sent => break,
                None => {}
            }
        }
    }
    decoder.drain();
    while let Some(picture) = decoder.get_picture()? {
        show(&mut run, &picture);
    }
    Ok(run)
}

/// Copies the visible samples into `target`, which keeps its memory like a buffer of a pool.
fn copy(picture: &Picture, target: &mut Vec<u8>) {
    target.resize(picture.width() * picture.height() * 6, 0);
    let mut rest = target.as_mut_slice();
    for plane in [PlaneId::Y, PlaneId::U, PlaneId::V] {
        match picture.plane(plane) {
            Some(PictureSamples::Eight(samples)) => {
                for row in samples.visible_rows() {
                    let (head, tail) = rest.split_at_mut(row.len());
                    head.copy_from_slice(row);
                    rest = tail;
                }
            }
            Some(PictureSamples::Ten(samples)) => {
                for row in samples.visible_rows() {
                    let (head, tail) = rest.split_at_mut(row.len() * 2);
                    for (bytes, sample) in head.as_chunks_mut().0.iter_mut().zip(row) {
                        *bytes = sample.to_le_bytes();
                    }
                    rest = tail;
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
) -> Result<Run, Box<dyn Error>> {
    let (alignment, parser) = match path {
        "fragmented" => ("none", "splotparse !"),
        _ => ("tu", ""),
    };
    let delay = match path {
        "slow-sink" => options.period * 2,
        _ => Duration::ZERO,
    };
    // One picture period is one millisecond in the pipeline.
    let pipeline = gst::parse::launch(&format!(
        "appsrc name=src format=time block=true max-buffers=2 max-bytes=0 \
         caps=video/x-av2,stream-format=annexb,alignment={alignment},framerate=1000/1 ! {parser} \
         splotdec threads={} frame-delay={} ! appsink name=sink sync=false",
        options.threads, options.frame_delay,
    ))?;
    let pipeline = pipeline
        .downcast::<gst::Pipeline>()
        .map_err(|_| "no pipeline")?;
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
    let inputs: Vec<Vec<gst::Buffer>> = options
        .units
        .iter()
        .map(|(time, unit)| {
            let size = if parser.is_empty() {
                unit.len()
            } else {
                FRAGMENT
            };
            let buffers = unit.chunks(size).map(|part| {
                let mut buffer = gst::Buffer::from_slice(part.to_vec());
                if let Some(buffer) = buffer.get_mut() {
                    buffer.set_pts(gst::ClockTime::from_mseconds(*time));
                }
                buffer
            });
            buffers.collect()
        })
        .collect();

    pipeline.set_state(gst::State::Playing)?;
    let start = Instant::now();
    lock(&run).start = start;
    let end = std::thread::scope(|scope| {
        scope.spawn(|| {
            for ((time, _), buffers) in options.units.iter().zip(inputs) {
                wait(options, is_paced, start, *time);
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

/// Gives the timestamp and the visible rows of `sample` to `visit`.
fn show(sample: &gst::Sample, visit: &mut Visit) -> Option<()> {
    let buffer = sample.buffer()?;
    let info = gst_video::VideoInfo::from_caps(sample.caps()?).ok()?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info).ok()?;
    visit(&buffer.pts()?.mseconds().to_le_bytes());
    for plane in 0..frame.n_planes() {
        let stride = usize::try_from(*frame.plane_stride().get(plane as usize)?).ok()?;
        let bytes = usize::try_from(frame.comp_pstride(plane)).ok()?;
        let bytes = bytes * frame.comp_width(plane) as usize;
        let rows = frame.plane_data(plane).ok()?.chunks(stride);
        for row in rows.take(frame.comp_height(plane) as usize) {
            visit(row.get(..bytes)?);
        }
    }
    Some(())
}
