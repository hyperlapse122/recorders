# SecondBrain Note verification results

What was measured, and with what. The facts in the [protocol](protocol.md) and the
[recordings guide](recordings.md) come from here.

**The code in this repository has not talked to a recorder yet.** The runs with a
real recorder and with the manufacturer's firmware used an earlier implementation
of the same protocol. The driver keeps its messages, limits, and retries.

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

## Real recorder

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

- This driver with a real recorder.
- `bound`, `delfile`, `format`, `unbound`, and `default` with a real recorder. Only
  the simulator has answered them.
- Recordings in stereo.
- What the recorder does when a button press is not repeated, and that it does so
  after one second.
- Speeds with large files. The largest had 258,760 bytes, so the
  [Wi-Fi threshold](recordings.md#download-over-wi-fi) is an extrapolation.
