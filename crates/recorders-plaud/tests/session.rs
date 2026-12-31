//! Connections and commands, against the simulated recorder.

#![allow(clippy::unwrap_used)] // clippy.toml only covers functions with #[test].

mod common;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::{Bench, block_on, event};
use plaud_simulator::{Cloud, CommandFault, NotePro, Options};
use recorders_core::{Event, IfUnregistered, Phase, RecorderError};
use recorders_plaud::{PlaudBatteryMode, PlaudFindMy, PlaudSettings};

const HOUR: Duration = Duration::from_secs(3600);

fn options() -> Options {
    Options::default()
}

fn recording(id: u32) -> Phase {
    Phase::Recording {
        id: Some(id.to_string()),
    }
}

fn paused(id: u32) -> Phase {
    Phase::Paused {
        id: Some(id.to_string()),
    }
}

fn now() -> u32 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap().as_secs() as u32
}

#[test]
fn connects_and_reads_the_status() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        assert_eq!(recorder.model(), "Plaud Note Pro");
        assert_eq!(recorder.serial(), "8810000000000001");
        let status = recorder.status().await.unwrap();
        assert_eq!(status.name.as_deref(), Some("Plaud Note Pro"));
        assert_eq!(status.firmware.as_deref(), Some("V67585"));
        let battery = status.battery.unwrap();
        assert_eq!((battery.percent, battery.charging), (82, Some(false)));
        let storage = status.storage.unwrap();
        assert_eq!(storage.free_bytes, 62_000_000_000);
        assert_eq!(storage.total_bytes, 62_541_529_088);
        assert_eq!(status.phase, Phase::Idle);
        // The clock was set, and event 138 was answered.
        assert!(
            bench
                .air
                .with(|recorder, at| recorder.time(at))
                .abs_diff(now())
                <= 1
        );
        assert_eq!(bench.commands()[..2], [1, 4]);
        assert_eq!(bench.count(138), 1);
    });
}

#[test]
fn stays_connected_after_the_deadlines_of_the_recorder() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        recorder.status().await.unwrap();
        bench.air.advance(HOUR);
        recorder.status().await.unwrap();
        assert_eq!(bench.air.connections(), 1);
    });
}

#[test]
fn a_recorder_that_knows_the_key_does_not_ask_for_it() {
    block_on(async {
        let remembering = Options {
            remembers_key: true,
            ..options()
        };
        let mut bench = Bench::new(remembering).await;
        for _ in 0..2 {
            let recorder = bench.connected().await;
            recorder.status().await.unwrap();
            recorder.disconnect().await;
        }
        assert_eq!(bench.air.connections(), 2);

        // It encrypts for the old key, which the new one cannot open.
        bench.cloud.change_key();
        let account = bench.cloud.sign_in().await.unwrap();
        bench.use_account(account);
        let error = bench.connect(IfUnregistered::Fail).await.unwrap_err();
        assert_eq!(error, RecorderError::Unauthorized);
    });
}

#[test]
fn refuses_another_owners_account() {
    block_on(async {
        let mut bench = Bench::new(options()).await;
        let stranger = Cloud::new();
        stranger.set_account("another-account");
        bench.use_account(stranger.sign_in().await.unwrap());
        let error = bench.connect(IfUnregistered::Fail).await.unwrap_err();
        assert_eq!(error, RecorderError::Unauthorized);
        assert_eq!(bench.air.connections(), 2, "one more attempt, then no more");
        assert_eq!(bench.account.last_serial(), None);
        assert!(!bench.air.with(|recorder, _| recorder.is_connected()));
    });
}

#[test]
fn tries_again_when_the_phone_or_the_recorder_fails() {
    block_on(async {
        let bench = Bench::new(options()).await;
        // GATT status 133 on Android.
        bench.air.refuse_connections(5);
        // The recorder does not answer the account once, and drops the link once.
        bench.air.with(|recorder, _| {
            recorder.fail_command(1, CommandFault::Ignore);
            recorder.fail_command(1, CommandFault::DropLink);
        });
        bench.connected().await;
        assert_eq!(bench.air.connections(), 5 + 3);

        let bench = Bench::new(options()).await;
        bench.air.refuse_connections(6);
        let error = bench.connect(IfUnregistered::Fail).await.unwrap_err();
        assert!(matches!(error, RecorderError::Platform { .. }));
        assert_eq!(bench.air.connections(), 6);
    });
}

#[test]
fn rejects_an_unknown_protocol() {
    block_on(async {
        let newer = Options {
            protocol: 21,
            ..options()
        };
        let bench = Bench::new(newer).await;
        let error = bench.connect(IfUnregistered::Fail).await.unwrap_err();
        assert!(matches!(error, RecorderError::Unsupported { reason } if reason.contains("21")));
    });
}

#[test]
fn records_pauses_resumes_and_stops() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        let phase = recorder.start().await.unwrap();
        let (id, _) = bench.air.with(|recorder, _| recorder.active()).unwrap();
        assert!(id.abs_diff(now()) <= 1, "named after the clock");
        assert_eq!(phase, recording(id));
        assert_eq!(recorder.start().await, Err(RecorderError::Busy));
        bench.air.advance(Duration::from_secs(5));
        assert_eq!(recorder.pause().await.unwrap(), paused(id));
        // The recorder's state does not say that it is paused.
        assert_eq!(recorder.status().await.unwrap().phase, paused(id));
        let again = recorder.pause().await.unwrap_err();
        assert!(matches!(again, RecorderError::Refused { reason } if reason.contains("already")));
        assert_eq!(recorder.recordings().await, Err(RecorderError::Busy));
        assert_eq!(recorder.resume().await.unwrap(), recording(id));
        let again = recorder.resume().await.unwrap_err();
        assert!(matches!(again, RecorderError::Refused { .. }));
        assert_eq!(recorder.stop().await.unwrap(), Phase::Idle);
        let idle = recorder.stop().await.unwrap_err();
        assert!(
            matches!(idle, RecorderError::Refused { reason } if reason.contains("no recording"))
        );
        assert_eq!(recorder.recordings().await.unwrap()[0].id, id.to_string());
    });
}

#[test]
fn explains_why_a_recording_did_not_start() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        for (status, reason) in [
            (1, "storage"),
            (3, "microphone"),
            (7, "battery"),
            (8, "firmware"),
        ] {
            bench
                .air
                .with(|recorder, _| recorder.set_refusal(Some(status)));
            let error = recorder.start().await.unwrap_err();
            assert!(
                matches!(error, RecorderError::Refused { reason: found } if found.contains(reason))
            );
        }
        bench.air.with(|recorder, _| recorder.set_usb_disk(true));
        let error = recorder.start().await.unwrap_err();
        assert!(matches!(error, RecorderError::Refused { reason } if reason.contains("USB")));
    });
}

#[test]
fn follows_the_button_and_the_battery() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        bench.air.with(|recorder, at| recorder.press_button(at));
        let started = event(&recorder, |event| {
            matches!(event, Event::PhaseChanged { .. })
        })
        .await;
        let (id, _) = bench.air.with(|recorder, _| recorder.active()).unwrap();
        assert_eq!(
            started,
            Event::PhaseChanged {
                phase: recording(id)
            }
        );
        bench.air.with(|recorder, _| recorder.set_battery(true, 81));
        let battery = event(&recorder, |event| {
            matches!(event, Event::BatteryChanged { .. })
        })
        .await;
        let Event::BatteryChanged { battery } = battery else {
            unreachable!()
        };
        assert_eq!((battery.percent, battery.charging), (81, Some(true)));
        bench.air.advance(Duration::from_secs(5));
        bench.air.with(|recorder, at| recorder.press_button(at));
        let stopped = event(&recorder, |event| {
            matches!(event, Event::PhaseChanged { .. })
        })
        .await;
        assert_eq!(stopped, Event::PhaseChanged { phase: Phase::Idle });
    });
}

#[test]
fn a_running_recording_outlives_the_connection_and_a_paused_one_ends() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        recorder.start().await.unwrap();
        let (id, _) = bench.air.with(|recorder, _| recorder.active()).unwrap();
        recorder.disconnect().await;
        bench.air.advance(Duration::from_secs(5));
        let recorder = bench.connected().await;
        assert_eq!(recorder.status().await.unwrap().phase, recording(id));
        recorder.pause().await.unwrap();
        recorder.disconnect().await;
        let recorder = bench.connected().await;
        assert_eq!(recorder.status().await.unwrap().phase, Phase::Idle);
        assert_eq!(recorder.recordings().await.unwrap()[0].id, id.to_string());
    });
}

#[test]
fn lists_every_page_with_the_newest_recording_first() {
    block_on(async {
        let ids: Vec<u32> = (0..20).map(|index| 1_700_000_000 + index * 100).collect();
        let many = Options {
            recordings: ids.iter().map(|&id| (id, Duration::from_secs(2))).collect(),
            repeats_list: true,
            ..options()
        };
        let bench = Bench::new(many).await;
        let recorder = bench.connected().await;
        for _ in 0..2 {
            let recordings = recorder.recordings().await.unwrap();
            let found: Vec<_> = recordings
                .iter()
                .rev()
                .map(|found| found.id.clone())
                .collect();
            let expected: Vec<_> = ids.iter().map(ToString::to_string).collect();
            assert_eq!(found, expected);
            assert_eq!(
                recordings[0].started_at,
                UNIX_EPOCH + Duration::from_secs(1_700_001_900)
            );
            assert_eq!((recordings[0].duration, recordings[0].crc32), (None, None));
            let size = bench
                .air
                .with(|recorder, _| recorder.file(ids[19]).unwrap().len());
            assert_eq!(recordings[0].bytes, size as u64);
        }
        let empty = Options {
            recordings: Vec::new(),
            ..options()
        };
        let bench = Bench::new(empty).await;
        let recordings = bench.connected().await.recordings().await.unwrap();
        assert!(recordings.is_empty());
    });
}

#[test]
fn a_missing_list_does_not_end_the_connection() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        bench.air.with(|recorder, _| recorder.set_usb_disk(true));
        let error = recorder.recordings().await.unwrap_err();
        assert!(matches!(error, RecorderError::Refused { reason } if reason.contains("USB")));
        bench.air.with(|recorder, _| recorder.set_usb_disk(false));
        assert_eq!(recorder.recordings().await.unwrap().len(), 3);
        assert_eq!(bench.air.connections(), 1);
    });
}

#[test]
fn a_command_without_a_reply_ends_the_connection() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        bench
            .air
            .with(|recorder, _| recorder.fail_command(20, CommandFault::LoseReply));
        assert_eq!(recorder.start().await, Err(RecorderError::NoReply));
        let error = recorder.status().await.unwrap_err();
        assert!(matches!(error, RecorderError::Disconnected { .. }));
        // It obeyed all the same.
        let recorder = bench.connected().await;
        let phase = recorder.status().await.unwrap().phase;
        assert!(matches!(phase, Phase::Recording { .. }));
    });
}

#[test]
fn a_status_can_miss_what_the_firmware_does_not_know() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        bench.air.with(|recorder, _| {
            for command in [6, 9, 108] {
                recorder.fail_command(command, CommandFault::Ignore);
            }
        });
        let status = recorder.status().await.unwrap();
        assert_eq!((status.battery, status.storage), (None, None));
        assert_eq!(status.name, None);
    });
}

#[test]
fn a_lost_link_ends_the_connection() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let recorder = bench.connected().await;
        bench.air.with(NotePro::disconnect);
        let ended = loop {
            if let Err(error) = recorder.next_event().await {
                break error;
            }
        };
        assert!(matches!(ended, RecorderError::Disconnected { .. }));
        bench.connected().await.status().await.unwrap();
    });
}

#[test]
fn changes_the_name() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let (recorder, plaud) = bench.plaud().await;
        plaud.set_name(" 회의실 녹음기 ".into()).await.unwrap();
        assert_eq!(
            bench.air.with(|recorder, _| recorder.name().to_owned()),
            "회의실 녹음기"
        );
        let name = recorder.status().await.unwrap().name;
        assert_eq!(name.as_deref(), Some("회의실 녹음기"));
        for name in ["", "  ", "a\0b", &"a".repeat(32), &"가".repeat(11)] {
            let error = plaud.set_name(name.into()).await.unwrap_err();
            assert!(matches!(error, RecorderError::InvalidInput { .. }));
        }
        assert_eq!(bench.count(107), 1);
        plaud.set_name("a".repeat(31)).await.unwrap();
        recorder.start().await.unwrap();
        let busy = plaud.set_name("Later".into()).await;
        assert_eq!(busy, Err(RecorderError::Busy));
    });
}

#[test]
fn old_firmware_has_no_battery_modes() {
    block_on(async {
        let settings = async |firmware| {
            let bench = Bench::new(Options {
                firmware,
                ..options()
            })
            .await;
            let (_, plaud) = bench.plaud().await;
            let low = plaud.set_battery_mode(PlaudBatteryMode::LowPower).await;
            let automatic = plaud.set_battery_mode(PlaudBatteryMode::Automatic).await;
            let settings = plaud.settings().await.unwrap();
            (low.is_ok(), automatic.is_ok(), settings.battery_mode)
        };
        assert_eq!(settings(65_791).await, (false, false, None));
        let low = Some(PlaudBatteryMode::LowPower);
        assert_eq!(settings(65_792).await, (true, false, low));
        let automatic = Some(PlaudBatteryMode::Automatic);
        assert_eq!(settings(66_304).await, (true, true, automatic));
    });
}

#[test]
fn changes_the_other_settings() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let (recorder, plaud) = bench.plaud().await;
        let settings = PlaudSettings {
            battery_mode: Some(PlaudBatteryMode::Normal),
            beacon: Some(false),
            find_my: Some(PlaudFindMy::Off),
        };
        assert_eq!(plaud.settings().await.unwrap(), settings);
        plaud.set_beacon(true).await.unwrap();
        plaud.start_find_my().await.unwrap();
        assert_eq!(bench.air.with(|recorder, _| recorder.setting(49)), Some(1));
        let changed = PlaudSettings {
            beacon: Some(true),
            find_my: Some(PlaudFindMy::WaitsForPairing),
            ..settings
        };
        assert_eq!(plaud.settings().await.unwrap(), changed);
        plaud.set_usb_disk(true).await.unwrap();
        plaud.set_usb_disk(false).await.unwrap();
        let payloads = bench.air.with(|recorder, _| {
            let received = recorder.received().iter();
            received
                .filter(|received| received.command == 103)
                .map(|received| received.payload.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(payloads, [[0], [1]]);

        recorder.start().await.unwrap();
        let busy = Err(RecorderError::Busy);
        assert_eq!(plaud.start_find_my().await, busy);
        assert_eq!(plaud.reset_find_my().await, busy);
        let mode = plaud.set_battery_mode(PlaudBatteryMode::Normal).await;
        assert_eq!(mode, busy);
        plaud.set_beacon(false).await.unwrap();
    });
}

#[test]
fn a_change_that_the_recorder_ignores_is_an_error() {
    block_on(async {
        let bench = Bench::new(options()).await;
        let (recorder, plaud) = bench.plaud().await;
        bench.air.with(|recorder, _| {
            recorder.fail_command(8, CommandFault::Keep);
            recorder.fail_command(107, CommandFault::Keep);
        });
        let refused = |result| matches!(result, Err(RecorderError::Refused { .. }));
        assert!(refused(plaud.set_beacon(true).await));
        assert!(refused(plaud.set_name("Desk".into()).await));
        plaud.set_beacon(true).await.unwrap();
        plaud.set_name("Desk".into()).await.unwrap();

        bench.air.with(|recorder, _| recorder.remove_setting(49));
        let missing = plaud.set_beacon(true).await;
        assert!(matches!(missing, Err(RecorderError::Unsupported { .. })));
        assert_eq!(plaud.settings().await.unwrap().beacon, None);

        // A reset ends the connection, however long the restart takes.
        bench
            .air
            .with(|recorder, _| recorder.fail_command(128, CommandFault::Ignore));
        plaud.reset_find_my().await.unwrap();
        let ended = recorder.status().await;
        assert!(matches!(ended, Err(RecorderError::Disconnected { .. })));
    });
}

#[test]
fn resetting_find_my_restarts_the_recorder() {
    use recorders_core::MaintenanceSupport::{RequiresIdle, Unsupported};

    block_on(async {
        let bench = Bench::new(options()).await;
        let (recorder, plaud) = bench.plaud().await;
        let caps = plaud.maintenance_capabilities();
        assert_eq!(caps.unbind_ownership, Unsupported);
        assert_eq!(caps.format_storage, Unsupported);
        assert_eq!(caps.factory_reset, Unsupported);
        assert_eq!(caps.reset_find_my, RequiresIdle);
        assert_eq!(caps.grant_access, Unsupported);
        assert_eq!(caps.revoke_access, Unsupported);
        plaud.start_find_my().await.unwrap();
        plaud.reset_find_my().await.unwrap();
        let error = recorder.status().await.unwrap_err();
        assert!(matches!(error, RecorderError::Disconnected { .. }));
        let (_, plaud) = bench.plaud().await;
        let find_my = plaud.settings().await.unwrap().find_my;
        assert_eq!(find_my, Some(PlaudFindMy::Off));
        assert_eq!(bench.count(128), 1);
    });
}
