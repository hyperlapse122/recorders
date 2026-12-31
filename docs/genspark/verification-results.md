# SecondBrain Note verification results

What was measured, and with what. The facts in the [protocol](protocol.md) and the
[recordings guide](recordings.md) come from here.

## This repository with a real recorder, December 31, 2026

One registered SecondBrain Note, on a Mac with macOS 27.4, an iPhone, a Linux
computer, and a Samsung phone with Android 17 (API level 37). The Rust columns are
`recorders-desktop`. The Swift columns are the bindings, `CoreBluetoothRadio`, and
`WiFiHotspot` from `examples/apple`. The Kotlin column is the bindings,
`AndroidBluetooth`, and `AndroidHotspot` from `examples/android`. An empty cell was
not tested.

| Feature | Rust, macOS | Swift, macOS | Swift, iPhone | Rust, Linux | Kotlin, Android |
| --- | --- | --- | --- | --- | --- |
| Find, connect, authenticate, status | Passed | Passed | Passed | Passed | Passed |
| Start, pause, resume, stop | Passed | Passed | Passed | Passed | Passed |
| Live audio of 8 seconds, with every packet in the download | Passed, 400 packets | Passed, 401 packets | Passed, 351 packets | Passed, 369 packets | Passed, 403 packets |
| List, with exactly the new recording | Passed | Passed | Passed | Passed | Passed |
| Cancel a download, then finish it | Passed | Passed | Passed | Passed | Passed |
| A second full download, with the same bytes | Passed | Passed | Passed | Passed | Passed |
| Delete the new recording, and leave the others in the list | Passed | Passed | Passed | Passed | Passed |
| Disconnect, connect again | Passed | Passed | Passed | Passed | Passed |
| 816,000 bytes: cancel at 30 percent, continue on a new connection, cancel at 60 percent, finish, and compare with a full download | Passed | Passed | Passed, with Wi-Fi | Passed | Passed |
| The same with Wi-Fi: cancel there, continue over Bluetooth, and copy the whole file over Wi-Fi | Passed | | Passed | Passed | Passed |

- The 816,000 bytes took 21 seconds over Bluetooth on the Mac, which is 38,800 bytes
  a second. The iPhone got about 7,500 bytes a second in the same place. In another
  place, they took 19 seconds on Android and 113 seconds on Linux, which is 7,200
  bytes a second. The reason for the slow transfer on Linux was not examined.
- Over Wi-Fi the whole call took 20 to 34 seconds on the Mac and 37 seconds on the
  iPhone. The Mac had joined after about 28 seconds and left 5 seconds later. Its
  adapter was idle before and after. It took 20 and 31 seconds on Linux, and 15
  seconds on Android, which had asked for consent at the transfer before.
- The files of Linux and Android are identical. FFmpeg decoded the files completely.
  Nobody rated the sound.
- **The listing says more than the file has.** The long file has 408 seconds of audio,
  and the listing says 419. A recording of 120 seconds without a pause has 117. Both
  lack about 2.5 percent, so the difference grows with the length. The reason is not
  known. A file is complete all the same: its size and CRC-32 match the listing.

The first runs found two faults, which are fixed:

- **`*APP#filecmd#0#` over Bluetooth stops the recorder.** Sent while the recorder
  transferred a packet, it ended the radio link within a second, twice in two runs.
  macOS reported a supervision timeout, so the recorder fell silent. It advertised
  again, and no recording was lost. The driver now waits for the packet and ends the
  transfer with packet 0. The connection survived this each time.
- **The last packet can be too long.** After a download skipped packets, the last one
  had 24,480 bytes instead of 8,160. The bytes of the file came first, as the CRC-32
  of the file shows. A download in order got the right size. The driver now drops
  the rest.

The runs below with a real recorder and with the manufacturer's firmware used an
earlier implementation of the same protocol.

## Tests of this driver

`cargo test -p recorders-genspark -p genspark-simulator` drives the driver through
the public API against a simulated recorder. The simulator has its own
implementation of the encryption and the messages. Bluetooth is simulated, and
Wi-Fi is a TCP connection on one computer. The tests cover:

- split and merged notifications, a wrong key, silence, a lost link, and a
  recording that continues without a connection
- the button, a command that was not heard, a start without audio, late answers
- lost, damaged, repeated, slow, and unfinished file packets, a changed
  recording, a missing or wrong CRC-32, and a cancelled download that continues
- an access point that fails, stalls, stays on, or is declined, a network that
  cannot be restored, and a link that does not come back
- deletion, format, unbinding, and reset with and without an answer

`cargo test -p genspark-firmware` drives it through a model of the link layer too, and
its `renode` test through the emulated radio, with a program of our own in place of
the firmware.

An AES block from OpenSSL, checksums of known Ogg files, and a second Ogg reader
check the codecs.

## Real recorder, earlier implementation

All runs below used one recorder, SKU 602 with protocol 24, which already had an
owner. Nobody registered, unbound, formatted, or reset it, and nobody deleted a
recording. The recordings were short tests.

### Protocol

| What was done | What was seen |
| --- | --- |
| Connect from Linux, macOS, Android, and an iPhone | The handshake worked on each. The answer to `algkey` has 16 arbitrary bytes, and a decoder that expected text failed. |
| Record 5 seconds with quality 1 | A file of 10,160 bytes with 254 packets, which FFmpeg decoded to 5.08 seconds |
| Record 6 seconds with quality 2 and pause for 2 seconds | 301 live packets before the stop, 306 in the file, 6.12 seconds, mono |
| Start with the button | The session showed the recording within a second. |
| Carry the recorder away during a recording | It continued to record. The file has 129.4 seconds and decodes to its end. |
| The same again, and come back | The link came back 92 seconds after the loss, during the recording, and live audio continued. The button stopped it 1.6 seconds later. |
| Compare live audio with the file of that walk | All 316 packets after the return are in the file. The 243 packets before the loss have gaps, so a weak link loses live audio. The file is complete. |
| Record for 45 seconds on Android | About 49 of 50 packets arrived each second, once the application read fast enough. |

### Bluetooth downloads

| What was done | What was seen |
| --- | --- |
| Copy 206,800 bytes next to the computer | 22 seconds. The CRC-32 matched. 103.4 seconds of audio |
| Copy 258,760 bytes at about -80 dBm | Packets of 24,480 bytes with pauses of up to 1.6 seconds. A limit of 1.5 seconds for a whole packet failed. With a limit between the pieces, it survived the pauses, but the link itself ended before a packet was complete. |
| Copy seven files of 10,160 to 258,760 bytes to an iPhone | All had the listed CRC-32, and FFmpeg decoded each to its end. |

### Wi-Fi downloads

| What was done | What was seen |
| --- | --- |
| Copy 258,760 bytes to Linux | 17 seconds. The CRC-32 matched. |
| Copy 39,400 bytes to macOS | 30 seconds, nearly all of it for joining |
| Copy 93,320 bytes to Android | Android asked for consent after 10 seconds. The file arrived within 9 seconds after that. The next copy needed no consent and took 12 seconds in total. |
| Copy 88,160 bytes to an iPhone, three times | 12 to 15 seconds each. The application waited 3 seconds for the network before it asked iOS to join. Without that wait, the iPhone got no address on the network. |
| Android, first attempts | Android scanned once before the network was on and then not again for up to 18 seconds. It found the network 29 seconds after the request. A limit of 30 seconds was too short. |
| Decline the network on Android | The recorder turned its access point off by itself, and Bluetooth came back. The copy was complete 89 seconds after the refusal. A limit of 36 seconds was too short. |
| Decline the network on an iPhone | The copy was complete over Bluetooth after 99 seconds. |
| Leave Android's question unanswered for 60 seconds | The copy was completed over Bluetooth and was identical. |
| Break the connection after 36,047 of 88,160 bytes | The copy was completed over Bluetooth and was identical. |
| Stop the application right after the request for the access point | The recorder advertised again 102 seconds after the request. |
| Cancel 1.5 seconds after the start on Android | The connection stayed usable. |

## Manufacturer firmware in an emulator

The unmodified firmware 1.4.6 ran in the hardware emulator Renode with a model of
the radio. The client was the earlier implementation, not this driver. The
[emulator guide](firmware.md) explains the setup and what is still open.

| What was done | What was seen |
| --- | --- |
| Authenticate, record, listen, stop, list, copy over Bluetooth, and connect again | The copy had the CRC-32 that the firmware listed, and began with the live audio. |
| Lose the link during a recording | The firmware continued, announced the recording after the next connection, and sent live audio without a command. One file existed at the end. |
| Halt the processor and request the listing | The request ended without an answer. |
| Press the button twice | The recording started and stopped, and one file existed. |
| Start without the setting for "has an owner" | The firmware did not start a recording. |

## Not verified

- This driver on Windows with a real recorder.
- This driver with the button, a lost link, or a declined network on a real recorder.
- `bound`, `format`, `unbound`, and `default` with a real recorder. Only
  the simulator has answered them.
- Recordings in stereo.
- What the recorder does when a button press is not repeated, and that it does so
  after one second.
- Files of more than 816,000 bytes.
