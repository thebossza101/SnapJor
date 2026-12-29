//! Screen video as MP4. A pause ends one segment and a resume starts the next; they are joined at the end.
use crate::app::{send, App};
use crate::screen::{video_stream, Display};
use crate::store::{err, Res};
use block2::RcBlock;
use objc2::runtime::Bool;
use objc2::AnyThread;
use objc2_av_foundation::*;
use objc2_core_media::{kCMTimeZero, CMTimeRange};
use objc2_foundation::*;
use screencapturekit::prelude::SCStream;
use screencapturekit::recording_output::*;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const FINISH_TIMEOUT: Duration = Duration::from_secs(20);

struct Segment {
    stream: SCStream,
    output: SCRecordingOutput,
    done: mpsc::Receiver<Res<()>>,
    stopping: Arc<AtomicBool>,
}

impl Segment {
    fn start(app: &App, display: &Display, hide: &[u32], microphone: bool, path: &Path) -> Res<Self> {
        let config = SCRecordingOutputConfiguration::new().map_err(err)?.with_output_url(path).map_err(err)?
            .with_video_codec(SCRecordingOutputCodec::H264).with_output_file_type(SCRecordingOutputFileType::MP4);
        let (tx, done) = mpsc::channel();
        let failed = tx.clone();
        // macOS can end the recording itself, for example from its button in the menu bar. That is the same as pressing Stop.
        let stopping = Arc::new(AtomicBool::new(false));
        let (app, asked) = (app.clone(), stopping.clone());
        let ended = Arc::new(move || {
            if !asked.load(Ordering::SeqCst) {
                send(&app, "main", "recorder-hud-action-forward", json!("stop"));
            }
        });
        let (finished, broken) = (ended.clone(), ended.clone());
        let events = RecordingCallbacks::new()
            .on_finish(move || { let _ = tx.send(Ok(())); finished(); })
            .on_fail(move |e| { let _ = failed.send(Err(e)); broken(); });
        let output = SCRecordingOutput::new_with_delegate(&config, events).ok_or("Screen recording needs macOS 15 or later")?;
        let stream = video_stream(display, hide, microphone, move || ended())?;
        stream.add_recording_output(&output).map_err(err)?;
        stream.start_capture().map_err(err)?;
        Ok(Self { stream, output, done, stopping })
    }

    /// Returns once the file is complete on disk.
    fn finish(self) -> Res<()> {
        self.stopping.store(true, Ordering::SeqCst);
        // Fails when macOS has ended the recording already, and the file still has to be complete.
        let removed = self.stream.remove_recording_output(&self.output).map_err(err);
        let result = self.done.recv_timeout(FINISH_TIMEOUT).map_err(|_| "The video file was not finished in time")?;
        self.stream.stop_capture().map_err(err)?;
        removed.and(result)
    }
}

pub struct Recorder {
    app: App,
    display: Display,
    hide: Vec<u32>,
    microphone: bool,
    dir: PathBuf,
    parts: Vec<PathBuf>,
    current: Option<Segment>,
}

impl Recorder {
    pub fn start(app: &App, display: Display, hide: Vec<u32>, dir: &Path) -> Res<Self> {
        std::fs::create_dir_all(dir).map_err(err)?;
        let mut recorder = Self { app: app.clone(), display, hide, microphone: microphone_allowed(), dir: dir.into(), parts: vec![], current: None };
        recorder.resume()?;
        Ok(recorder)
    }

    pub fn resume(&mut self) -> Res<()> {
        if self.current.is_none() {
            let path = self.dir.join(format!("part-{}-{}.mp4", crate::store::now_ms(), self.parts.len()));
            self.current = Some(Segment::start(&self.app, &self.display, &self.hide, self.microphone, &path)?);
            self.parts.push(path);
        }
        Ok(())
    }

    pub fn pause(&mut self) -> Res<()> {
        self.current.take().map_or(Ok(()), Segment::finish)
    }

    pub fn stop(mut self) -> Res<PathBuf> {
        if let Err(e) = self.pause() {
            eprintln!("[snapjor] last part of the recording: {e}");
        }
        let out = self.dir.join(format!("recording-{}.mp4", crate::store::now_ms()));
        match self.parts.as_slice() {
            [only] if playable(only) => std::fs::rename(only, &out).map_err(err)?,
            parts => {
                let good: Vec<_> = parts.iter().filter(|p| playable(p)).cloned().collect();
                if good.is_empty() {
                    return Err("The recording could not be saved".into());
                }
                join(&good, &out)?;
                good.iter().try_for_each(std::fs::remove_file).map_err(err)?;
            }
        }
        Ok(out)
    }
}

/// Asks once; a refusal only means the video has no sound.
fn microphone_allowed() -> bool {
    let Some(audio) = (unsafe { AVMediaTypeAudio }) else { return false };
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(audio) } {
        AVAuthorizationStatus::Authorized => true,
        AVAuthorizationStatus::NotDetermined => {
            let (tx, rx) = mpsc::channel();
            let answer = RcBlock::new(move |ok: Bool| { let _ = tx.send(ok.as_bool()); });
            unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(audio, &answer) };
            rx.recv().unwrap_or(false)
        }
        _ => false,
    }
}

fn file_url(path: &Path) -> objc2::rc::Retained<NSURL> {
    NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()))
}

/// A part whose recording failed can be cut off, and must not take the good ones with it.
#[allow(deprecated)] // See `join`.
fn playable(part: &Path) -> bool {
    unsafe { AVURLAsset::URLAssetWithURL_options(&file_url(part), None).duration().value > 0 }
}

/// Put the segments one after another without encoding them again.
#[allow(deprecated)] // The replacements are async only, and this already runs on a worker thread.
fn join(parts: &[PathBuf], out: &Path) -> Res<()> {
    let ns = |e: objc2::rc::Retained<NSError>| e.localizedDescription().to_string();
    unsafe {
        let movie = AVMutableComposition::composition();
        for part in parts {
            let asset = AVURLAsset::URLAssetWithURL_options(&file_url(part), None);
            let range = CMTimeRange { start: kCMTimeZero, duration: asset.duration() };
            movie.insertTimeRange_ofAsset_atTime_error(range, &asset, movie.duration()).map_err(ns)?;
        }
        let export = AVAssetExportSession::initWithAsset_presetName(AVAssetExportSession::alloc(), &movie, AVAssetExportPresetPassthrough)
            .ok_or("Could not join the recording")?;
        export.setOutputURL(Some(&file_url(out)));
        export.setOutputFileType(AVFileTypeMPEG4);
        let (tx, rx) = mpsc::channel();
        export.exportAsynchronouslyWithCompletionHandler(&RcBlock::new(move || { let _ = tx.send(()); }));
        rx.recv().map_err(err)?;
        if export.status() == AVAssetExportSessionStatus::Completed { Ok(()) } else { Err(export.error().map(ns).unwrap_or("Joining the recording failed".into())) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_off_part_is_not_playable() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("part.mp4");
        assert!(!playable(&part));
        std::fs::write(&part, b"cut off").unwrap();
        assert!(!playable(&part));
    }
}
