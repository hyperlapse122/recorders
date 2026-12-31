# Plaud Note Pro: the real firmware on an emulated board

`testing/plaud-firmware` runs the unmodified application of firmware V67585 (V1.8.1) in [Renode](https://renode.io/), on a board that we wrote. The driver connects to it through the same Bluetooth trait as on a phone. This checks the driver against the firmware, while `testing/plaud-simulator` only repeats what we know about it.

It needs one file from Plaud, which this repository does not contain. **Never commit that file or a part of it.** `cargo test --workspace` skips these tests.

## Get the file

Only this file runs:

| Field | Value |
| --- | --- |
| Length | 7,641,888 bytes |
| SHA-256 | `3edbafceb83f395bd202a13530b3ebbac2f41da7b03b58db1ac6377a01a6569c` |
| MD5 | `ada2362ddf6f14c35c525a41204c6eee`, as the account service reports it |

The account service names a download address in its reply to the [firmware lookup](account.md#firmware), also when the recorder is up to date. On December 30, 2026 the address for product 881 was [MFOTA_V1.8.1_20261012024324.bin](https://ota.plaud.ai/bins/MFOTA_V1.8.1_20261012024324.bin). It needed no credentials. The lookup went to `api-apne1.plaud.ai` and returned release id 1660, package type `full`, strategy `normal`, and a release start of `2026-10-20T09:24:00` without a time zone. The address can change or expire.

1. Check that you may use the file. Plaud's [User Agreement](https://www.plaud.ai/pages/user-agreement#MainContent) restricts access with unofficial clients, and a download does not include permission to run the file elsewhere. Ask [Plaud support](https://support.plaud.ai/hc/en-us/requests/new) when in doubt.
2. Save the file outside the repository, and do not change it.
3. Do not install it on a recorder. Installation [erases recordings](https://docs.plaud.ai/plaud-embedded/android-sdk#firmware-update-ota), and nothing here needs it.

The hash identifies the file that we tested. It does not prove that Plaud made it.

## Run the tests

Install Renode, and put `renode` on the `PATH`. We used version 1.17.1 on macOS. The board has not run on Windows. Then set the path to the file:

```sh
export PLAUD_NOTE_PRO_FIRMWARE="$HOME/plaud-firmware/MFOTA_V1.8.1_20261012024324.bin"
cargo test -p plaud-firmware --test firmware -- --ignored --skip the_owner
```

Each test starts its own board, which takes about 15 seconds. The four tests take about a minute together.

### Connect as the owner

The application accepts a phone only with a signature of its serial number, and only the account service can make one. If you own a Note Pro, one more test signs in to your account and gives the board the serial number of your recorder. It starts, pauses, resumes, and stops recordings from the driver and with the button. It listens live, lists, downloads, deletes, changes the name, connects the charger, and connects again.

All of this happens on the board. The test does not change your recorder or register anything. Put each value in a file that only you can read, and do not share the output of a failed run:

```sh
PLAUD_EMAIL_FILE=… PLAUD_PASSWORD_FILE=… PLAUD_RESPONSE_KEY_FILE=… PLAUD_SERIAL_FILE=… \
  cargo test -p plaud-firmware --test firmware the_owner -- --ignored
```

The [account page](account.md#encrypted-replies) explains the response key.

## Use the board

The binary boots the file and takes commands from the terminal. `--help` lists them.

```sh
cargo run -p plaud-firmware -- "$PLAUD_NOTE_PRO_FIRMWARE"
```

For example, `tap` turns the display on, `press` starts a recording, and `screen home.bmp` writes the picture. The picture has 120 by 240 pixels in the orientation of the panel, so the text lies on its side. `log` shows the last messages: lines with `app` come from the application, and lines with `rom:` from our ROM.

For sound from the microphones, pass an Ogg Opus file with `--sound`. The audio processors would encode 20 ms of mono sound into 80 bytes, so the file needs such packets:

```sh
ffmpeg -i input.wav -ac 1 -ar 48000 -c:a libopus -b:a 32k -vbr off -frame_duration 20 sound.ogg
```

`--card` keeps the storage in a file between runs. The file is sparse, with an apparent size of 62.5 GB.

In a test, `Board` is the Bluetooth of the client. Give the client its clock too:

```rust,ignore
let board = Board::boot(path, Options::default()).await?;
let client = RecorderClient::with_clock(Arc::new(board.clone()), None, drivers, board.clock());
```

### Time

The board has its own clock, which stops whenever the host is too busy to run it. A press of 1.2 seconds, a limit of the firmware, and the timestamps in the log are all in this time. The core takes the time for every limit of a connection from the `Clock` of the client, and `Board::clock` is the time of the board. So the limits of the driver get longer together with the replies of the recorder, and the driver needs no change for it.

On a slow host, tests take longer and nothing else changes. With Renode slowed down to about a sixth of real time, the test with a stranger's signature still passed, in 277 seconds instead of about 50. With the system clock in the client, the same test failed: the driver reported `NoReply` before the application refused the signature. An owner's session once passed at a fifth of real time, where the reply to the start of a recording took six real seconds. The limit for that reply is four.

These parts stay in real time:

- The requests to the account service.
- The limit of 180 seconds for each step of the boot.
- A stopped board. After 30 seconds without a report of its time, or when Renode ends, the clock goes on in real time, so that every wait ends.

The clock moves in steps of 100 ms.

## What is real and what is modeled

The file holds no ROM of the chip, no radio controller, and no programs that Renode can run for the two audio processors. Everything outside the application is ours.

| Part | What runs |
| --- | --- |
| Application | The first bank of the file, unchanged, on a Cortex-M4F. It owns the user interface, the recording logic, the file system, the settings, and the phone protocol. |
| ROM | Our replacement in `testing/plaud-firmware/rom`, written in Rust. It provides the scheduler, heap, timers, C library, AES, and Bluetooth calls that the application expects at fixed addresses. |
| Peripherals | C# models of the display, button, charger, battery gauge, vibration motor, clocks, motion sensor, storage, and DMA. |
| Radio | The ROM passes GATT events to this process. There is no radio timing, pairing, or encryption at the Bluetooth layer. |
| Audio processors | A model of their shared memory, which hands over sound that was encoded before. |

### Boot

1. The ROM sets up the memory, copies the vector table of the application, and jumps to its reset entry.
2. The application starts its tasks, formats the empty storage, and advertises.
3. The host asks the ROM to call the two functions of the application that store the serial number and the owner state. A factory and an account do this to a real recorder, so the file contains neither.
4. The host resets the processor. The flash and the storage keep their contents, and the application now advertises its serial number.
5. The host waits until the opening animation ends, because the application ignores its button until then.

### Which answers come from the application

The host never writes a reply for the application. It passes writes in and notifications out. These observations separate the two:

- Without an owner, the display shows a pairing code. With one, it shows the battery and a mark for the button. The host has no such pictures.
- A press of 1.2 seconds starts a recording, runs the motor, and writes an Ogg Opus file to the storage. The test finds the packets that it played in that file.
- A signature of the right length that Plaud did not make ends the connection, and the log of the application says `signature failed`.
- A malformed signature ends the connection too. With only the processor halted, the same write gets no answer.

### Limits

- **Account.** We do not replace the key of the application or skip its check. Without the owner's account, a session ends at the signature.
- **Sound.** There is no microphone path, noise reduction, or level. The waveform moves at a constant level. The application drops the first packets of a recording.
- **Radio.** Wi-Fi, Find My, Bluetooth audio, and radio timing are missing. The board allows one phone at a time. That rule is ours, not the application's. A write finishes when the application took it.
- **Power.** The application reads the battery every 30 seconds, so a new level appears late. Sleep saves no time.
- **ROM.** Of the 254 services that our ROM names, 64 only return a fixed value and write nothing to the log. A call to any other service writes `rom: missing` and returns 0. The application goes on after one of its own assertions fails, and logs the failure. Paths that no test reaches may need such a service.
- **Second bank.** Updates and the switch between the banks are not modeled.
- **Speed.** The processor model runs 100 million instructions per second. We did not measure that on a recorder.

## Facts about the file

The loader relies on these. The hash of the file guarantees them, so it does not check them again.

| Where | What |
| --- | --- |
| Offset `0x0` | `PLAUD.AI` |
| Offsets `0xA8` to `0x1A3` | 21 records of 12 bytes: flash address u32, length u32, and 4 unknown bytes |
| Offset `0x1A4` | The components in the order of the records, up to `0x613A3C`. Each length includes a header of `0x200` bytes that does not go to the flash |
| Component 3 | The application, with the image id `0x2793`. It starts at its flash address plus `0x1000` |
| Component 11 | The header of the second bank |
| End of the application | The vector table (`0x370` bytes, for address `0x200000`), then data (`0x2148` bytes, for `0x418000`) and code (`0x36FC` bytes, for `0x314000`). The initial stack pointer is `0x418000` |
| `0x0210F3F8`, `0x0210F706` | The functions that store the serial number and the owner state |

The flash has 16 MiB and appears at `0x02000000` and at `0x04000000`, as [Realtek's guide UM007, section 6.4](https://manuals.plus/m/48e4d4b319d76b705fc50a0a692200e44af2d48c342ecd22c7515a42be06834e.pdf#page=32) says.

### Hardware

| Area | Evidence |
| --- | --- |
| Board | FCC ID [`2BQL2-PN0300`](https://device.report/fccid/2BQL2PN0300). The filing [declares](https://manuals.plus/m/607fa008ef4f70fd4c82354de6090dd07c2136e8dc2803e39625621fc7c8efdc.pdf#page=1) `PN0301` to `PN0309` as colors of the same circuit, and shows [photos of the inside](https://manuals.plus/m/9245d2f274986e26b4ee95e2a49a5493c864c4ad7bd99b2335f6ff382d92ce5d.pdf). |
| Processor | The file contains the text `RTL8773DO`, `MFOTA`, `V1.8.1`, and `FreeRTOS`. The application runs as RTL8773D code. [Realtek](https://www.realmcu.com/en/Products/RTL8773D-Series) lists a Cortex-M4F with up to 160 MHz, audio DSPs, and 16 MB of flash for the DO-CG part. The exact chip and its revision are not confirmed. |
| Parts | [Plaud](https://support.plaud.ai/hc/en-us/articles/50218478191257-What-is-the-difference-between-Note-and-Note-Pro) lists 64 GB of storage, four microphones, a voice pickup sensor, an AMOLED display, a Record button, a battery of 500 mAh, Bluetooth LE 5.4, and Wi-Fi. The [FCC report](https://device.report/m/e2504b0f5f55a71662100fb1893b710cc7581abb4e418601d2c3fbf185baf042.pdf#page=6) describes the Wi-Fi test mode and the antenna. |
| Button | [Plaud](https://support.plaud.ai/hc/en-us/articles/50947244050201-Start-recording) says that holding it starts a recording with one vibration and stops it with two. A short press marks a moment and gives one vibration. |
| Display | [Plaud](https://support.plaud.ai/hc/en-us/articles/50942892063129-Instant-View-display-status-indicators) says that it shows a waveform while recording, a blinking white dot when it dims, a purple marker for a marked moment, an orange symbol for a pause, a QR code without an owner, and a green bolt [while charging](https://support.plaud.ai/hc/en-us/articles/50944474357145-Charge-the-device). It [turns off by itself](https://support.plaud.ai/hc/en-us/articles/50153458289177-Can-I-power-off-my-Plaud-device). There is [no separate status light](https://support.plaud.ai/hc/en-us/articles/50942826721689-Main-Components). |
| USB | [Plaud](https://support.plaud.ai/hc/en-us/articles/50947269502105-Transfer-files) says that the port only charges. The firmware still has a [USB disk setting](protocol.md#commands). |

### Other versions

| Version | Evidence |
| --- | --- |
| V67585 (V1.8.1) | One recorder reported it over Bluetooth on December 27, 2026. This is the file above. |
| V67328 (V1.7.0) | An [owner's report](https://github.com/Shawn-TKD/plaud-direct-pc-research/blob/main/firmware-research/NOTE-PRO-VS-NOTEPIN-S.md) gives 7,632,016 bytes and SHA-256 `493afef5c7efe30fefd26c686e4537493ec652001eb8174e8082cf3aceb23a2e`. It also names an `RTL8773DO` marker and a separate Wi-Fi component. We never had the file. |
| V1.3, V1.5, V1.6 | Plaud names them for the [automatic battery mode](https://support.plaud.ai/hc/en-us/articles/51379256572185-How-do-I-switch-the-battery-mode-of-my-Plaud-Note-Pro), in a [picture of the updater](https://support.plaud.ai/hc/article_attachments/58668329511193), and for [automatic transfers](https://support.plaud.ai/hc/en-us/articles/50947269502105-Transfer-files). |
| V1.0 | The label of the sample in the FCC report. |

Another version needs its own offsets and may need more of the ROM.

## Change the ROM

The repository contains the built ROM, so the board needs no Thumb compiler. The `rust-toolchain.toml` of the repository fixes the compiler, and CI compares the built bytes. After a change in `testing/plaud-firmware/rom` or of the compiler, run:

```sh
testing/plaud-firmware/rom/build.sh
testing/plaud-firmware/rom/build.sh --check
```

`scripts/check-public.py` rejects the new bytes until you review them and add their hash to `reviewedBinaries` in `scripts/check-public.json`. Keep the old hashes, because CI also checks the history.

## Results

The driver of this repository, on December 31, 2026, with Renode 1.17.1 on a Mac:

| Check | Result |
| --- | --- |
| The boot leads to an advertisement with the stored serial number, the owner state, build 67585, and protocol 20 | Passed |
| Pairing code, home screen, and charging mark | Passed. We also looked at the pictures. |
| The driver refuses a recorder without an owner | Passed |
| The button starts and stops three recordings, and the file on the card has the sound | Passed |
| The application refuses the signature of a stranger, twice in a row, and the driver reports `Disconnected` | Passed |
| A halted processor gives no answer, and the driver reports `NoReply` | Passed |
| The session of the owner: status, recording, live audio, pause, the button, list, download with the played packets, deletion, name, charger, and a second connection | Passed |

The same board gave these results with an earlier client, on December 30, 2026. They describe the firmware and the board, not this driver:

- The session of the owner passed: status, recording from the phone and with the button, pause, live audio, list, download with the played packets, deletion, name, charger, and a second connection. The same kind of session passed in an Android and in an iOS application.
- A tone of 440 Hz came back from a download with the same pitch and level.
- 45 recordings in one session passed.
- The display followed the battery from 80 to 12 percent.
- The storage and the serial number survived a restart.
