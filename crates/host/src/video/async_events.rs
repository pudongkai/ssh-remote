//! Drives an asynchronous encoder one frame at a time. The encoder asks for
//! input and announces output through events that may come at any time and in
//! any order; each has to be answered exactly once.

use std::time::{Duration, Instant};

use anyhow::{bail, Result};

/// Longest wait for one frame. Generous, since a graphics card can be slow to
/// wake from idle, but short enough not to hold up stopping the encoder.
const TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    NeedInput,
    HaveOutput,
    /// Anything that needs no answer.
    Other,
}

/// One output of the encoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// Index of the frame it belongs to, as given to `submit`.
    pub index: i64,
    pub data: Vec<u8>,
    pub keyframe: bool,
}

/// The encoder's side of the conversation.
pub trait AsyncEncoder {
    type Frame: ?Sized;

    /// The next pending event, without waiting.
    fn poll_event(&mut self) -> Result<Option<Event>>;
    /// Waits a moment for more events.
    fn idle(&mut self);
    fn submit(&mut self, index: i64, frame: &Self::Frame, force_keyframe: bool) -> Result<()>;
    /// Answers one `HaveOutput`. `None` when it only announced a new output
    /// format; the picture follows with another event.
    fn take_output(&mut self) -> Result<Option<Output>>;
}

/// Counts unanswered events and matches outputs to frames. Belongs to one
/// encoder and is dropped with it.
pub struct FrameLoop {
    timeout: Duration,
    needs_input: u32,
    has_output: u32,
    next_index: i64,
    /// The previous frame got no output in time. Its output is dropped when it
    /// comes, so the next frame must not refer to it.
    timed_out: bool,
}

impl Default for FrameLoop {
    fn default() -> Self {
        FrameLoop::with_timeout(TIMEOUT)
    }
}

impl FrameLoop {
    fn with_timeout(timeout: Duration) -> Self {
        FrameLoop { timeout, needs_input: 0, has_output: 0, next_index: 0, timed_out: false }
    }

    /// Encodes one frame and waits for its output. `None` when it did not come
    /// in time; a second timeout in a row is an error.
    pub fn encode<E: AsyncEncoder>(&mut self, encoder: &mut E, frame: &E::Frame, force_keyframe: bool) -> Result<Option<Output>> {
        let deadline = Instant::now() + self.timeout;
        while self.needs_input == 0 {
            // Late outputs; some encoders take no input before they are fetched.
            if self.has_output > 0 {
                self.fetch(encoder)?;
            } else if !self.receive(encoder, deadline)? {
                return self.missed("the encoder asked for no input");
            }
        }
        self.needs_input -= 1;
        let index = self.next_index;
        self.next_index += 1;
        encoder.submit(index, frame, force_keyframe || self.timed_out)?;
        loop {
            while self.has_output == 0 {
                if !self.receive(encoder, deadline)? {
                    return self.missed("the encoder gave no output");
                }
            }
            match self.fetch(encoder)? {
                Some(output) if output.index == index => return self.accept(output),
                _ => {}
            }
        }
    }

    fn accept(&mut self, output: Output) -> Result<Option<Output>> {
        if self.timed_out && !output.keyframe {
            bail!("no keyframe after a dropped frame");
        }
        self.timed_out = false;
        Ok(Some(output))
    }

    fn fetch<E: AsyncEncoder>(&mut self, encoder: &mut E) -> Result<Option<Output>> {
        self.has_output -= 1;
        encoder.take_output()
    }

    /// Counts one event, waiting for it until `deadline`; false when none came.
    fn receive<E: AsyncEncoder>(&mut self, encoder: &mut E, deadline: Instant) -> Result<bool> {
        loop {
            match encoder.poll_event()? {
                Some(Event::NeedInput) => self.needs_input += 1,
                Some(Event::HaveOutput) => self.has_output += 1,
                Some(Event::Other) => {}
                None if Instant::now() >= deadline => return Ok(false),
                None => {
                    encoder.idle();
                    continue;
                }
            }
            return Ok(true);
        }
    }

    fn missed(&mut self, what: &str) -> Result<Option<Output>> {
        if std::mem::replace(&mut self.timed_out, true) {
            bail!("{what} in time, twice in a row");
        }
        tracing::warn!("{what} in time; skipping the frame");
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::Event::{HaveOutput, NeedInput, Other};
    use super::*;

    /// Plays back events and outputs, and records what was submitted.
    #[derive(Default)]
    struct Script {
        events: VecDeque<Event>,
        outputs: VecDeque<Option<Output>>,
        submitted: Vec<(i64, bool)>,
    }

    impl AsyncEncoder for Script {
        type Frame = ();

        fn poll_event(&mut self) -> Result<Option<Event>> {
            Ok(self.events.pop_front())
        }
        fn idle(&mut self) {
            std::thread::sleep(Duration::from_millis(1));
        }
        fn submit(&mut self, index: i64, _frame: &(), force_keyframe: bool) -> Result<()> {
            self.submitted.push((index, force_keyframe));
            Ok(())
        }
        fn take_output(&mut self) -> Result<Option<Output>> {
            Ok(self.outputs.pop_front().expect("one output per HaveOutput"))
        }
    }

    fn output(index: i64, keyframe: bool) -> Option<Output> {
        Some(Output { index, data: vec![index as u8], keyframe })
    }

    fn frame_loop() -> FrameLoop {
        FrameLoop::with_timeout(Duration::from_millis(10))
    }

    #[test]
    fn events_are_counted_in_any_order() {
        // Two requests at once, one more while waiting for output.
        let events = [NeedInput, NeedInput, Other, NeedInput, HaveOutput, HaveOutput, HaveOutput].into();
        let outputs = [output(0, true), output(1, false), output(2, false)].into();
        let mut script = Script { events, outputs, ..Script::default() };
        let mut frames = frame_loop();
        for i in 0..3 {
            assert_eq!(frames.encode(&mut script, &(), i == 0).unwrap(), output(i, i == 0));
        }
        assert_eq!(script.submitted, [(0, true), (1, false), (2, false)]);
        assert!(script.events.is_empty());
        assert_eq!((frames.needs_input, frames.has_output), (0, 0));
    }

    #[test]
    fn late_output_is_dropped_and_a_keyframe_forced() {
        let mut script = Script { events: [NeedInput].into(), ..Script::default() };
        let mut frames = frame_loop();
        assert_eq!(frames.encode(&mut script, &(), false).unwrap(), None);
        // The late output has to be fetched before more input is wanted.
        script.events = [HaveOutput, NeedInput, HaveOutput].into();
        script.outputs = [output(0, true), output(1, true)].into();
        assert_eq!(frames.encode(&mut script, &(), false).unwrap(), output(1, true));
        assert_eq!(script.submitted, [(0, false), (1, true)]);
    }

    #[test]
    fn late_output_arriving_after_the_next_input_is_dropped() {
        let mut script = Script { events: [NeedInput, NeedInput].into(), ..Script::default() };
        let mut frames = frame_loop();
        assert_eq!(frames.encode(&mut script, &(), false).unwrap(), None);
        script.events = [NeedInput, HaveOutput, HaveOutput].into();
        script.outputs = [output(0, true), output(1, true)].into();
        assert_eq!(frames.encode(&mut script, &(), false).unwrap(), output(1, true));
    }

    #[test]
    fn two_timeouts_in_a_row_fail() {
        let mut script = Script { events: [NeedInput].into(), ..Script::default() };
        let mut frames = frame_loop();
        assert!(frames.encode(&mut script, &(), false).unwrap().is_none());
        assert!(frames.encode(&mut script, &(), false).is_err());
    }

    #[test]
    fn frame_after_a_dropped_one_must_be_a_keyframe() {
        let mut script = Script { events: [NeedInput].into(), ..Script::default() };
        let mut frames = frame_loop();
        assert!(frames.encode(&mut script, &(), false).unwrap().is_none());
        script.events = [NeedInput, HaveOutput, HaveOutput].into();
        script.outputs = [output(0, true), output(1, false)].into();
        assert!(frames.encode(&mut script, &(), false).is_err());
    }

    #[test]
    fn format_change_waits_for_the_next_output() {
        let events = [NeedInput, HaveOutput, HaveOutput].into();
        let mut script = Script { events, outputs: [None, output(0, true)].into(), ..Script::default() };
        assert_eq!(frame_loop().encode(&mut script, &(), false).unwrap(), output(0, true));
    }
}
