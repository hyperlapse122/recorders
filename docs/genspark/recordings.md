# SecondBrain Note recordings

How the recorder stores recordings, and how the driver copies them. The
[protocol](protocol.md) explains the messages.

## Capacity

`*APP#mem#` is answered by `*DEV#mem#<free>#<total>#` in units of 1,024 bytes.
The recorder first sends zeros while it measures. Ignore them.

## Listing

1. `*APP#getlist#` is answered by `*DEV#flist#<bytes>#<packets>#`. Another answer,
   `*DEV#getlist#0#`, comes first.
2. `*APP#listreq#<status>#<number>#` requests one packet, from 1. The answer is
   `*DEV#listreq#<number>#<size>#<CRC-32>#` and the bytes.
3. `*APP#listreq#0#0#` ends it.

`status` is 0 for a first request, 1 after a packet with a wrong CRC-32, and 2
after a packet that did not arrive. The packets together are a JSON array:

| Field | Content |
| --- | --- |
| `sn` | The number of the file |
| `name` | The file name, such as `REC00001.raw` |
| `size` | The size in bytes |
| `start_time`, `end_time` | Unix seconds from the recorder's clock |
| `crc` | The CRC-32 of the file. It can be missing |
| `frame_size` | Unreliable: it says 80 for files with packets of 40 bytes |

Each number is a JSON number or text. The file numbers are only valid until the
next listing. They changed after the access point was on.

The driver reports `start_time` as `started_at` and the difference to `end_time`
as `duration`. Both times are whole seconds, so the two fields together still
identify the end. In two long recordings, the duration was about 2.5 percent longer
than the audio. An entry without a valid size and valid times is listed with
0 bytes and cannot be copied.

## Download over Bluetooth

`*APP#opusfile#<status>#<file>#<packet>#0#0#` requests one packet. The answer is

```text
*DEV#opusfile#<file>#<packets>#<packet>#<size>#<CRC-32>#
```

and the bytes. Packet 0 ends the transfer.

**Do not send `*APP#filecmd#0#` over Bluetooth.** During a packet it made a real
recorder drop the link. To cancel, the driver waits for the packet that it asked for,
and then requests packet 0.

- All packets but the last have the same size. Request packet 1 first to learn it.
  Packets of 24,480 bytes were seen.
- After a download skipped packets, the last packet has the full size. Only its
  start belongs to the file. This was measured over Bluetooth.
- The size differs between Bluetooth and Wi-Fi. A download that continues with the
  other one gets a packet that overlaps with what is there.
- At a signal strength of -80 dBm the recorder paused for up to 1.6 seconds within
  a packet. The driver waits 1.5 seconds for a packet to begin, and then up to 5
  seconds for more of it. It requests a packet up to four times.
- The recorder does not serve files during a recording. A press of its button ends
  a download with `Busy`.

## Download over Wi-Fi

1. `*APP#wifi#1#` turns on an access point. The answer is
   `*DEV#wifi#1#<IPv4>#<port>#<IPv4>#<port>#<SSID>#<passphrase>#`.
2. The recorder drops Bluetooth. The network appears within about 3 seconds.
3. Join it and open a TCP connection. The recorder greets with
   `*DEV#filecmd#1#`.
4. `*APP#filect#<status>#<file>#<packet>#0#0#` requests all packets from that one
   on. The answers look like those of `opusfile`, with the name `filect`. A new
   request replaces the running one.
5. `*APP#wifi#0#` turns the access point off, over TCP or Bluetooth. Over
   Bluetooth the answer is `*DEV#wifi#0#`.

An access point that nobody uses turns itself off after about 90 seconds. Only
then does the recorder accept Bluetooth again.

**When the driver uses it.** Joining takes long and interrupts the network of the
computer or phone. Bluetooth copied 206,800 bytes in 22 seconds, which is 9,400
bytes a second. Wi-Fi took at most 30 seconds for a small file, nearly all of it
for joining, and copied 258,760 bytes at 15,200 bytes a second including the
join. With `n` remaining bytes, Wi-Fi is faster when

```text
n / 9400 > 30 + n / 15200
```

That is true from about 740,000 bytes, or six minutes of audio. The driver uses
750,000. This is a cautious estimate, because it counts the join twice.

The gain depends on the Bluetooth of the computer or phone. An iPhone copied about
7,500 bytes a second, and Wi-Fi was much faster for 816,000 bytes. A Mac copied
38,800 bytes a second, and both took about as long.

**When something fails.**

| What happens | What the driver does |
| --- | --- |
| A packet has a wrong CRC-32 | It requests the packet again, up to four times in total. |
| No answer to a request | It repeats the request after 1 second and gives up after 5 seconds. |
| The transfer fails or the person declines the network | It turns the access point off, restores the network, waits for Bluetooth, lists the recordings again for the new file number, and continues over Bluetooth. |
| The access point does not confirm that it is off | It tries to connect for 90 seconds. |
| The caller cancels | It does the same clean-up, keeps the partial file, and returns `Cancelled`. |
| The recorder's button starts a recording | It returns `Busy`. |
| The local file cannot be written, or contradicts the recorder | It returns the error. Bluetooth would not help. |
| Bluetooth does not come back after a complete copy | The download succeeds, and the connection ends. |

## Checks

With a CRC-32 in the listing, the core compares the whole file with it. A download
continues at the first missing packet.

Without one, every packet is transferred again when a download continues, and
compared with the partial file. The audio format has to be valid, or the download
fails.

## Audio format

A file is a sequence of Opus packets without any header or length. All packets of
a file have the same size and contain one frame of 20 ms: 40 bytes in mono, 80
bytes in stereo. That is 2,000 or 4,000 bytes a second. The first byte of each
Opus packet tells the channels and the duration, and the driver uses it to find
the packet size.

The driver writes these packets into an Ogg Opus file without decoding them. The
header names an input sample rate of 32 kHz and a pre-skip of 0. A file with
another layout but a matching CRC-32 is stored as it is, with the extension
`.raw`.

## Deleting

| Command | Answer |
| --- | --- |
| `*APP#delfile#<file>#<name>#` | `*DEV#delfile#0#<file>#<name>#` |
| `*APP#format#` | `*DEV#fmtret#0#<free>#<total>#`, sometimes with three more numbers, or `*DEV#fmtret#<error>#` |
| `*APP#unbound#1#` | `*DEV#unbound#0#0#` |
| `*APP#default#` | `*DEV#default#0#` |

`unbound` removes the owner, and `default` resets the recorder to its factory
state. The driver allows both only for SKU 602 with protocol 24, on a recorder
with an owner and an empty listing.

The driver sends each of these commands once. It waits 3 seconds for a deletion,
30 for a format, and 8 for the others. When there is no answer, the result is
`UnknownOutcome`.
