use std::time::Duration;

use recorders_core::Phase;

/// How long a start may take until the first audio arrives, and a stop until it
/// is confirmed.
const SETTLE_LIMIT: Duration = Duration::from_secs(5);
/// How long a recording may be silent. The recorder sends about 50 packets a second.
const SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How long the audio of a recording can still arrive after its end.
pub(crate) const LATE_AUDIO: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Stage {
    #[default]
    Idle,
    /// Started or resumed, but no audio has arrived. Only audio proves that the
    /// recorder records.
    Starting,
    Recording,
    /// The recorder should be recording, but no audio arrives.
    Silent,
    Paused,
    /// Asked to stop, but not confirmed.
    Ending,
}

/// The recording that the recorder makes at the moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Take {
    pub(crate) stage: Stage,
    pub(crate) quality: u8,
    pub(crate) file: Option<String>,
    /// Whether the recorder confirmed the last start or resume.
    pub(crate) is_confirmed: bool,
    /// When the stage began, or the last audio arrived.
    pub(crate) since: Duration,
}

impl Take {
    /// What to tell the application, unless the recorder has not decided yet.
    pub(crate) fn phase(&self) -> Option<Phase> {
        let id = self.file.clone();
        match self.stage {
            Stage::Idle => Some(Phase::Idle),
            Stage::Recording | Stage::Silent => Some(Phase::Recording { id }),
            Stage::Paused => Some(Phase::Paused { id }),
            Stage::Starting | Stage::Ending => None,
        }
    }

    pub(crate) fn is_changing(&self) -> bool {
        matches!(self.stage, Stage::Starting | Stage::Ending)
    }

    /// When the current stage has lasted too long.
    pub(crate) fn deadline(&self) -> Option<Duration> {
        match self.stage {
            Stage::Starting | Stage::Ending => Some(self.since + SETTLE_LIMIT),
            Stage::Recording => Some(self.since + SILENCE_LIMIT),
            Stage::Idle | Stage::Silent | Stage::Paused => None,
        }
    }

    /// Whether a stop that the recorder reports is about this recording. The
    /// answer to an earlier stop can still arrive.
    pub(crate) fn is_ended_by(&self, file: Option<&str>) -> bool {
        match (self.stage, file, self.file.as_deref()) {
            (Stage::Idle, ..) => false,
            (_, Some(ended), Some(current)) => ended == current,
            (stage, ..) => stage == Stage::Ending,
        }
    }
}
