# The SecondBrain Note protocol

This is what the driver in `crates/recorders-genspark` knows about the Genspark
SecondBrain Note. It was learned from one recorder, SKU 602 with protocol 24.
Its firmware version is unknown. Statements from the manufacturer's firmware,
which ran unmodified in a [hardware emulator](firmware.md), are marked *(firmware)*.
The rest was seen with the recorder. See the
[verification results](verification-results.md).

The recorder needs two keys of the manufacturer: a 16-character app key and a
16-byte AES key. They are not in this repository.

## Advertisement

The name is `SecondBrain Note`. The recorder has no registered company
identifier, so the first two characters of its SKU are in the place of one. The
table counts from there. No service UUID was seen in the advertisement, so scan
without a filter.

| Bytes | Content |
| --- | --- |
| 0 to 2 | The SKU in ASCII, such as `602` |
| 3 to 8 | The hardware address, first byte first |
| 15 | Bit 6: the recorder has an owner |
| 16 to 19 | The abilities, big-endian. Bits 30 and 22 together: Wi-Fi. Bit 27: `algkey`. Bit 25: `rtc` |
| 20 | The protocol. The driver accepts 21 and later |
| 23, 24 | `NV` |

CoreBluetooth hides hardware addresses. Use these bytes as the serial number, and
the system's handle for the connection.

The recorder advertises neither during a connection nor while its access point
is on.

## GATT

| Use | UUID |
| --- | --- |
| Service | `06068d0c-6b97-11ef-b864-0240ac120002` |
| Commands, write without response | `06068d1c-6b97-11ef-b864-0241ac120002` |
| Answers, notify | `06068d2c-6b97-11ef-b864-0242ac120002` |
| Information, read | `06068d3c-6b97-11ef-b864-0243ac120002` |
| Battery level, read, in service `180f` | `2a19` |

The information is text with at least seven fields between commas. The sixth is
the name of the recorder. A battery level above 100 means that there is none.

## Messages

A command is `*APP#<name>#<fields>#` in one write. An answer is
`*DEV#<name>#<fields>#`. Bytes can follow an answer, and one of the fields is
their number. They can contain `#`.

Notifications split and merge answers without regard to their borders. Three
things make that harder:

- Some versions leave out the last fields of `record` and `devrec`. Only the next
  `*DEV#` or a pause of about 100 ms shows that they will not come.
- `algkey` is followed by 16 arbitrary bytes and `#`. They are usually not UTF-8.
- `ostype` and others have no fields or unknown ones.

After a damaged answer, look for the next `*DEV#`.

An answer does not say which command it belongs to, so only one
exchange can run at a time.

## Connecting

1. Connect and subscribe. The key command has 45 bytes and has to fit in one
   write.
2. Send the commands below in this order. SKU 602 gets all of them. Others get
   `algkey` and `rtc` when they have the ability, and no `switch`.

   | Command | Answer |
   | --- | --- |
   | `*APP#switch#` | none |
   | `*APP#appkey#<32 bytes>#` | `*DEV#appkey#0#`, or `1` for a wrong key |
   | `*APP#algkey#<16 random bytes>#` | `*DEV#algkey#<16 bytes>#` |
   | `*APP#rtc#<Unix seconds>#` | `*DEV#rtc#0#<seconds>#` |
   | `*APP#ostype#0#` | `*DEV#ostype#` |

3. The payload of `appkey` is a random IV, followed by the app key as one
   AES-128-CBC block without padding. The recorder reads a payload up to the
   first `#`, so choose another IV when one is in it.
4. A recorder without an owner is registered with `*APP#bound#1#`, answered by
   `*DEV#bound#0#1#`. It stores no name of the owner. Without an owner it does
   not start a recording *(firmware)*.
5. When a recording is active, the recorder announces it with `record` after it
   accepted the key. The driver waits up to 1.5 seconds for that, but only 100 ms
   after the answer to `ostype`.

The driver tries three times, with pauses of 2 and 4 seconds. A wrong key is
final. It waits 15 seconds for the link and 15 seconds for the answer to the key.

## Recording

`*APP#record#<action>#<quality>#1#` starts (1), pauses (2), resumes (3), or stops
(0) a recording. The quality is 0, 1, or 2, and its effect on the sound is not
known. The answer is

```text
*DEV#record#<action>#0#1084752896#<kind>#<elapsed ms>#<number>#<file>#
```

`kind` is 1 for an answer and 0 for an announcement. The number and the file can
be missing, always after a stop.

- The recorder sometimes does not hear a command. The driver sends it up to four
  times, 1.5 seconds apart, until it is confirmed.
- A confirmed start is not proof. Only live audio shows that it records. Audio
  without the confirmation proves nothing either: it can belong to the recording
  before.
- The driver treats audio as a recording whose announcement was lost, unless a
  recording ended in the last 5 seconds.
- The answer to an earlier stop can arrive after the next start. Compare the file.

Live audio arrives in `*DEV#stream#<bytes>#<packet size>#` with the packets
behind it, usually two packets of 40 bytes. Audio can still arrive after a pause
or a stop.

**Button.** A press sends `*DEV#devrec#<action>#<quality>#0#`. The application
has to answer with the matching `record` command. When it does not, the recorder
is believed to act alone after about a second.

**Lost link.** The recorder continues to record. After the next connection it
announces the recording and sends live audio again without a command.

The file name is the only identity of an active recording. The recorder can use a
name again after a deletion.

## Firmware updates

The driver does not update the firmware. [How the app does it](firmware.md#how-the-app-gets-and-sends-the-firmware)
is known from the app only.

## Storage and Wi-Fi

See [Recordings](recordings.md).
