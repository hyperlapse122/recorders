# SecondBrain Note firmware in an emulator

`testing/genspark-firmware` runs the manufacturer's firmware image in
[Renode](https://renode.io) without changing it. The firmware boots, sleeps and
wakes, reacts to its button, records from a synthetic microphone, and writes the
recording to an exFAT card image. A `RecorderClient` with the driver of this
repository can connect to it over a modeled Bluetooth LE baseband.

You supply the firmware, the chip's mask ROM, and the chip key. None of them is in
this repository. Most tests do not need them: use
[`testing/genspark-simulator`](../../testing/genspark-simulator) for a recorder
that runs in the process of the test.

**The driver of this repository has not talked to the manufacturer's firmware
yet.** The [status](#status) says what earlier runs prove.

## Run the firmware

### Collect the files

| File | Where it comes from |
| --- | --- |
| Firmware image | The Genspark download endpoint, from a browser that is signed in to your account. See [how the app gets the firmware](#how-the-app-gets-and-sends-the-firmware). |
| Mask ROM, 131,072 bytes | `rom.lst`, a disassembly listing of the BR28 mask ROM in [Buddie-AI/Buddie](https://github.com/Buddie-AI/Buddie). Convert it with the script below. |
| Chip key, 16 bits | The key that the flash controller uses to descramble the application. This project does not publish it. |
| Card image | An empty exFAT volume that you create. |

Keep these files on a local disk outside the checkout. Do not add the image, the
ROM, the key, or anything derived from them to Git, tests, CI, logs, pull
requests, packages, or releases.

Save this script outside the checkout and run it as `python3 rom.py rom.lst rom.bin`:

```python
import re, sys
rom = {}
for line in open(sys.argv[1], errors='replace'):
    if m := re.match(r'\s*([0-9a-f]+):\s+((?:[0-9a-f]{2} )*[0-9a-f]{2})\s', line):
        rom.update(enumerate(bytes.fromhex(m[2]), int(m[1], 16)))
open(sys.argv[2], 'wb').write(bytes(rom.get(at, 0) for at in range(0x20000)))
```

Create the card with [exfatprogs](https://github.com/exfatprogs/exfatprogs). The volume starts at the first sector, without a partition table.

```sh
truncate -s 512M card.img
mkfs.exfat card.img
```

### Make a recording

Install Renode 1.17.1 and put `renode` on `PATH`. From the checkout root, run:

```sh
cargo run --locked -p genspark-firmware -- \
	--image /path/to/image.bin --rom /path/to/rom.bin --key <HEX> \
	--card /path/to/card.img --registered --record
```

It holds the button to boot, presses it to start a recording of a 1 kHz tone, and
presses it again to stop. It took 70 to 90 seconds and ends with `none`, which
means that neither core stopped on a fault. The card then holds a `.raw` recording
and the index `uxfile.dat`. The card is the only input that the emulator writes to.

`--registered` starts the recorder with two settings: the one that marks it as
owned, and its Bluetooth name. Without the first, the firmware does not start a
recording.

### Connect the driver

`Firmware::start` boots the recorder in the background and returns a `Board`. Its
`Central` is the Bluetooth adapter and also the clock:

```rust,ignore
let board = Firmware { image, rom, key, card, registered: true, renode: "renode".into() }.start()?;
let central = board.central();
let client = RecorderClient::with_clock(central.clone(), None, vec![driver], central.clone());
let found = client.discover(Duration::from_secs(10)).await?;
let recorder = client.connect(found[0].clone(), IfUnregistered::Fail).await?;
```

The firmware checks the same two keys as a recorder does, so the driver needs the
keys of the manufacturer. `Board::press_button` presses the button, and
`Central::lose` breaks the link without a goodbye.

To keep the Renode monitor open, replace `--record` with `--radio <PORT>` and
connect `Central::new(port)` from another program. `include @press.resc` in the
monitor presses the button.

### Time

All limits of the driver count in the time of the board. The board stops every
10 ms of its time and waits for a permission. `Central` gives one at most every
10 ms of real time, and only after the last message was read. Therefore:

- The driver never has less real time for an answer than with a real recorder,
  however fast the emulator is.
- A slow emulator makes a run longer, but causes no timeout.
- The board stands still while the process of the driver does.
- Time also passes between two calls, because the driver always listens.

When Renode ends, the clock continues with real time, so every wait still ends.
While no `Central` is connected, the board runs freely.

### Control the recorder yourself

Without `--record`, `--radio`, and `--script`, the Renode monitor opens with the
board paused at the first instruction. `--script <PATH>` runs a Renode script and
exits. [`record.resc`](../../testing/genspark-firmware/renode/record.resc) is an
example.

| Monitor command | Effect |
| --- | --- |
| `emulation RunFor "1.2"` | Run for 1.2 virtual seconds |
| `sysbus.sfr Pin "PB1" 0` | Press the button. Use `1` to release it. |
| `sysbus.sfr MicHz 1000`, `sysbus.sfr MicLevel 0.25` | Set the tone's frequency and its level relative to full scale |
| `sysbus.sfr BatteryMillivolts 3700` | Set the battery voltage |
| `sysbus.sfr SerialLog` | List the LED colors that the firmware sent |
| `sysbus.cpu Fault` | Show why a core stopped, or `none` |

A press must last about 2.2 seconds. Wait about 1.2 seconds after boot before the first one.

### Resolve errors

The command exits with status `2` for a usage error and `1` when it cannot run.

| Message | What to do |
| --- | --- |
| The header does not name SKU 602 | Pass the update image for the SecondBrain Note as downloaded. |
| The mask ROM file has *n* bytes | Convert the listing again with the script above. |
| Renode was not found | Install Renode and add it to `PATH`. |
| `undefined instruction` at `pc=6000100`, then `Renode stopped with exit status: 3` | The chip key is wrong. |
| `CPU stopped` at another address | The firmware reached an instruction or a register that the board model lacks. The message names it. |

## What runs and what stands in

| Part | In the emulator |
| --- | --- |
| Both application cores (Jieli JL701N, BR28, `pi32v2`) | Execute the image and the mask ROM instruction by instruction. An instruction without known semantics stops the core. |
| Interrupts, timers, DMA, MMU, internal flash, SPI, GPIO, battery ADC, watchdog, RTC, CRC | Modeled as far as this image uses them |
| Microphone converter, Fourier engine, math coprocessor | Modeled. The input is a synthetic tone. |
| Storage chip | Modeled as an eMMC part. Its contents are your card image. |
| Power core (P11) | **Not executed.** It has a different instruction set. A stand-in answers its mailbox and runs the low-power timer. |
| Bluetooth LE baseband | Modeled for one advertiser and one connection. The link layer, the host stack, GATT, and the recorder's protocol are the firmware's own code. The model moves their packets to and from `Central`. Every packet arrives. Radio frequency, channel hopping, whitening, access addresses, CRC, and encryption are not modeled. The model sends nothing while the firmware has both receive buffers full. |
| Classic Bluetooth | **Not modeled** |
| Wi-Fi coprocessor | **Not modeled.** `Central` is no `Hotspot`, so the driver copies everything over Bluetooth. |
| Bootloader | Not part of an update image. The emulator sets the values that it hands to the application. |

These points are inferred from how the firmware uses them. No chip manual or recorder confirmed them:

- The meaning of the math coprocessor modes, the Fourier engine's output gain, and the converter scales. The 1 kHz tone comes back at 1 kHz and about 1.8 times its input level. The level difference is unexplained.
- The bootloader's hand-off values, the flash and eMMC identities, and the setting that means "registered".
- The interrupt nesting rules and the speed of 300 million instructions per second. At 96 million, encoding fell behind the microphone and the recording never stopped.
- That the ROM listing, which comes from another product with the same chip family, matches the recorder's ROM.
- The registers and the parameter block of the baseband, and the setting that holds the Bluetooth name.
- The instruction semantics, which come from [jvitkauskas/pi32v2-isa](https://github.com/jvitkauskas/pi32v2-isa) (CC0-1.0).

## The image

| Fact | Value |
| --- | --- |
| File | `OTA_T2617_GSPK_A1_SV1.4.6_0A89-15E91C8B_20261102.bin`, 763,122 bytes |
| SHA-256 | `b045e3efb5d277b68bdebf41bac59b95657246de3f9e0699ec0d8f752b042c5d` |
| Header | 20 bytes of text: `<<`, SKU `602`, `GSPK`, `HWA1`, `1.4.7`, `>>`. The file name and the download ID say 1.4.6. |
| Payload | The application, scrambled in 32-byte blocks. The chip descrambles it while reading, and the emulator does the same. |
| Location | Internal flash offset `0x10000`, mapped at `0x06000000`. Execution starts at `0x06000100`. |

`fsck.exfat` reports a wrong name hash for the files that the firmware creates and no other error. The firmware computes that hash differently from the exFAT specification, and calculating its algorithm by hand gives the stored values.

## How it is built

The library joins the files in
[`testing/genspark-firmware/renode`](../../testing/genspark-firmware/renode) in a
temporary directory and starts Renode there. `cpu.cs` is the processor,
`peripherals.cs` the devices, `radio.cs` the Bluetooth baseband, and `br28.repl`
the board. `Central` is the other end of the connection: it answers the link layer
and L2CAP signaling, and uses the GATT client that `recorders-desktop` has for
Linux.

`generate-isa.py` in the same directory generates `isa-table.txt` and
`isa-exec.txt` from a description of the instruction set:

```sh
python3 testing/genspark-firmware/renode/generate-isa.py /path/to/pi32v2.toml
```

The checked-in files come from `pi32v2.toml` at commit
[`3608ed1`](https://github.com/jvitkauskas/pi32v2-isa/blob/3608ed19bc21324f8ecfe79cc0018d05e43d9563/isa/pi32v2.toml)
(CC0-1.0).

## Tests

| Command | Needs | What it checks |
| --- | --- | --- |
| `cargo test -p genspark-firmware` | Nothing | The inputs and the command line. The time and the link layer of `Central`. The driver with `Central` and a simulated recorder that plays the board: record, listen, copy, connect again, lose the link, silence, and the button. |
| `cargo test -p genspark-firmware --test renode -- --ignored` | Renode | The board compiles, loads, and runs. A small program of our own takes the place of the firmware: it advertises, accepts the driver, and answers the handshake, the status, and a listing with prepared packets. |
| `cargo test -p genspark-firmware --test image -- --ignored` | Renode, the files above, and the two keys | The same scenarios as the first row with the manufacturer's firmware, and a recording to the card |

The last command reads these variables:

```sh
export NOTE_FIRMWARE_IMAGE=/path/to/image.bin NOTE_FIRMWARE_ROM=/path/to/rom.bin
export NOTE_FIRMWARE_KEY=<HEX> NOTE_FIRMWARE_CARD=/path/to/empty-card.img
export NOTE_APP_KEY=<TEXT> NOTE_AUTH_AES_KEY_HEX=<HEX>
```

The recording test, `the_firmware_records_a_tone_to_its_card`, does not need the
two keys. It copies the card, makes the recording, and checks four results. The
image is unchanged. The index names one recording with its size. The CRC-32 that
the firmware stored matches the file. The file consists of mono Opus packets of
40 bytes.

## Status

The tests with the manufacturer's firmware have not run with the code of this
repository, because its files were not available on the computer that it was written on. The
results below come from runs of image 1.4.6 with an earlier client of the same
protocol, which had its own GATT code and its own session.

They prove that the models are complete enough for the firmware to do these
things, and that the firmware speaks the protocol as the
[protocol document](protocol.md) describes it. They do not prove that this driver
works with the firmware, or that a recorder behaves like the emulator.

Since those runs, the models changed in one place: `radio.cs` could lose a packet
of the central that arrived in the same moment as an empty exchange.

| Gate | Earlier client | This driver |
| --- | --- | --- |
| 1. The identified image executes | Passed | Needs no driver. Not run again |
| 2. The button and a known audio input produce a recording on virtual storage | Passed | Needs no driver. Not run again |
| 3. An application exchanges commands with the firmware | Passed | Open. Passed with the program of our own on the board |
| 4. File transfer, disconnect, reconnect, and restart | Passed over Bluetooth for transfer, disconnect, and reconnect | Open |
| 5. Responses stop when the firmware's processor stops | Passed | Open |

Open for both: Wi-Fi, and a restart of the recorder. The
[verification results](verification-results.md#manufacturer-firmware-in-an-emulator)
list what was seen.

## Update a physical Note

1. Sign in to the Genspark app on a phone and connect the SecondBrain Note over Bluetooth.
2. Charge the Note to at least 20%. Stop recording and let sync and Fast Transfer finish.
3. In **AI Notes**, open the device bar and go to **Device Details**. Open **Firmware version** to read the installed version. A red badge indicates that Genspark is offering an update for the connected device.
4. Select **Confirm Firmware Update**, then **Start Update**. Keep the app in front until **Update Complete** and wait for the Note to reconnect.

If the update fails, move the phone closer to the Note, reconnect, and use the retry option if it appears. The app chooses the offered update. The Help Center says that an up-to-date message means no update is offered at that moment. [Genspark Help Center](https://www.genspark.ai/helpcenter/secondbrain-note), [Genspark Shop update instructions](https://shop.genspark.ai/blogs/secondbrain-note/how-do-i-update-my-device-firmware)

## How the app gets and sends the firmware

These findings come from static analysis of the Android app, version 3.2.8, and from one download in a signed-in browser on 2026-12-30. No update was run.

| Step | Read in the app or measured | Inferred or unknown |
| --- | --- | --- |
| Check | `GET https://www.genspark.ai/api/hardware/firmware/check?current_version=0.0.1&device_type=genhalo` offers the current image. | |
| Download | `GET https://www.genspark.ai/api/hardware/firmware/download?firmware_id=genhalo_v1.4.6` returns JSON with `data.download_url`, `file_size` and `md5`. Open that URL to get the file. | |
| Access | A request without a session returned HTTP 403 with `cf-mitigated: challenge`. | You need a signed-in browser. This project does not bypass the challenge or extract session tokens. |
| Start | The app writes `*APP#upgrade#` followed by the file size, the packet size, and the packet count. | The order of the three fields was inferred from the order in which the code loads them. |
| Send | The recorder requests a packet with `*DEV#otareq#<status>#<number>#`. The app replies with `*APP#ota#<number>#<length>#<check>#` and the bytes. | |
| Check value | Protocol 18 and later uses CRC-32 for each packet. Earlier protocols use an 8-bit sum. | |
| Stop | The app writes `*APP#otactrl#0#`. The recorder replies with `*DEV#otactrl#`. | |
| Version | `*APP#version#` returns two text fields. | The meaning of the second field is unknown. |

The app reads the image as raw bytes at packet offsets and does not parse or decrypt it. The recorder reports separate errors for the version, device code, `idMark`, SKU, file size, and whole-file verification.

## Device identity

The recorder that this project knows advertises SKU `602` and protocol `24`. The
FCC filing identifies a SecondBrain Note from MAINFUNC PTE. LTD as model `GSA011`,
FCC ID `2BVQJ-GSA011`. The image header names SKU `602`. The filing does not link
its model to that SKU. See the [protocol](protocol.md) and a
[mirror of the FCC filing](https://fccid.io/2BVQJ-GSA011).
