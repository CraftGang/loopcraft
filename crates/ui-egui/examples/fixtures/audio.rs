//! The audio capture fixture of the snapshot example: shared state behind the audio settings and
//! the recorder, selected by `--audio-fixture <json>`. The step methods attach it through the
//! app's `attach_*` methods, as production attaches on the step.

use std::cell::RefCell;
use std::rc::Rc;

use loopcraft_ui_egui::{AudioRecorder, AudioSettingsHost, InputInfo, Latency, LoopcraftApp, Monitored, TakeFile};
use serde_json::{Value, json};

/// The one output device the fixture lists; long, so the settings page shows how it is clipped.
const SPEAKERS: &str = "Snapshot studio interface with extended output device name";

/// What the fixture's input holds between its host handle and the step methods.
#[derive(Default)]
struct AudioState {
    /// Whether the recorder is attached (a second attach changes nothing).
    attached: bool,
    /// No input device: `start` fails and `input` says nothing.
    missing: bool,
    /// The take that is open.
    take: Option<TakeFile>,
    /// Samples for the next take, written into it at `stop`.
    armed: Vec<f32>,
    /// The loudest sample heard since `level` was last asked.
    peak: f32,
    monitored: Option<Monitored>,
    monitor_level: f32,
}

/// Capture state shared by the fixture's output and input hosts.
#[derive(Clone)]
pub struct AudioFixture {
    shared: Rc<RefCell<AudioState>>,
}

/// The audio settings host: one output, no inputs, and whatever rate was asked opens at 48 kHz.
struct AudioOutput;

impl AudioSettingsHost for AudioOutput {
    fn outputs(&self) -> Vec<String> {
        vec![SPEAKERS.into()]
    }

    fn inputs(&self) -> Vec<String> {
        Vec::new()
    }

    fn apply(&mut self, prefs: &loopcraft_engine::prefs::Prefs) -> Result<String, String> {
        if prefs.output_device == "gone" { Err("no such device".into()) } else { Ok(format!("{SPEAKERS}\n48000 Hz, 2 ch")) }
    }
}

/// The recorder: a take is a file the step methods write the heard samples into.
struct Recorder(Rc<RefCell<AudioState>>);

impl AudioRecorder for Recorder {
    fn start(&mut self, mut file: TakeFile) -> Result<(), String> {
        let mut state = self.0.borrow_mut();
        if state.missing {
            return Err("no audio input device".into());
        }
        file.begin(1, 48000);
        // The input hears what was armed as the take starts.
        let heard = state.armed.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        state.peak = state.peak.max(heard);
        state.take = Some(file);
        Ok(())
    }

    fn stop(&mut self) -> Result<TakeFile, String> {
        let mut state = self.0.borrow_mut();
        let mut file = state.take.take().ok_or_else(|| "no active snapshot take".to_string())?;
        let armed = std::mem::take(&mut state.armed);
        file.write(&armed);
        Ok(file)
    }

    fn level(&mut self) -> f32 {
        let mut state = self.0.borrow_mut();
        let peak = std::mem::take(&mut state.peak);
        match &state.monitored {
            Some(to) => {
                to.ring.push(state.monitor_level, state.monitor_level);
                peak.max(state.monitor_level)
            }
            None => peak,
        }
    }

    fn monitor(&mut self, to: Option<Monitored>) -> Result<(), String> {
        self.0.borrow_mut().monitored = to;
        Ok(())
    }

    fn input(&mut self) -> Option<InputInfo> {
        (!self.0.borrow().missing).then_some(InputInfo { channels: 1, latency: Latency { frames: 240, rate: 48000 } })
    }
}

impl AudioFixture {
    /// The fixture for `spec`, or `None` for a `null` spec.
    pub fn install(spec: &Value) -> Option<Self> {
        if spec.is_null() {
            return None;
        }
        let missing = spec["input"]["missing"].as_bool().unwrap_or(false);
        Some(AudioFixture { shared: Rc::new(RefCell::new(AudioState { missing, ..AudioState::default() })) })
    }

    /// Hands `samples` to the open take, or arms them for the next one.
    fn hear(&self, samples: Vec<f32>) {
        let mut state = self.shared.borrow_mut();
        if state.take.is_some() {
            let heard = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
            state.peak = state.peak.max(heard);
            if let Some(take) = state.take.as_mut() {
                take.write(&samples);
            }
        } else {
            state.armed = samples;
        }
    }

    /// Answers the step method `method` (`harness.attachAudioOutput`, `harness.attachAudioInput`,
    /// …), or `None` when it is not this fixture's.
    pub fn handle(&mut self, app: &mut LoopcraftApp, method: &str, params: &Value) -> Option<Result<Value, String>> {
        let reply = match method {
            "harness.attachAudioOutput" => {
                if params["pending"].as_bool().unwrap_or(false) {
                    return Some(Err("pending is not supported: the host answers at once".into()));
                }
                app.attach_audio_settings(Box::new(AudioOutput));
                Ok(json!(true))
            }
            "harness.attachAudioInput" => {
                let attached = self.shared.borrow().attached;
                if !attached {
                    if let Some(missing) = params["missing"].as_bool() {
                        self.shared.borrow_mut().missing = missing;
                    }
                    self.shared.borrow_mut().attached = true;
                    app.attach_audio_recorder(Box::new(Recorder(self.shared.clone())));
                }
                Ok(json!(true))
            }
            "harness.audioSamples" => {
                let level = params["level"].as_f64().filter(|v| (-1.0..=1.0).contains(v));
                let frames = params["frames"].as_u64().filter(|n| (1..=48000).contains(n));
                let attached = self.shared.borrow().attached;
                match (attached, level, frames) {
                    (true, Some(level), Some(frames)) => {
                        self.hear(vec![level as f32; frames as usize]);
                        Ok(json!(frames))
                    }
                    _ => Err("attach input and supply level -1..1 and frames 1..48000".into()),
                }
            }
            "harness.returnSweep" => {
                if !self.shared.borrow().attached {
                    return Some(Err("attach the snapshot input first".into()));
                }
                let mut heard = vec![0.0; 48000];
                for (sample, sweep) in heard.iter_mut().skip(1000).zip(loopcraft_dsp::sweep(48000)) {
                    *sample = sweep * 0.3;
                }
                self.hear(heard);
                Ok(json!(1000))
            }
            "harness.monitorLevel" => {
                let level = params["level"].as_f64().filter(|v| (0.0..=1.0).contains(v));
                let mut state = self.shared.borrow_mut();
                match level {
                    Some(level) if state.monitored.is_some() => {
                        state.monitor_level = level as f32;
                        Ok(json!(level))
                    }
                    _ => Err("enable snapshot input monitoring and supply level 0..1".into()),
                }
            }
            _ => return None,
        };
        Some(reply)
    }
}
