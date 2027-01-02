# Plaud Note Pro: protocol

This unofficial reference describes protocol version 20, over Bluetooth and over the recorder's own Wi-Fi. It comes from one Note Pro with firmware V67585, and from that firmware on an [emulated board](firmware.md). [Verification results](verification-results.md) says what was observed where. Other firmware can differ.

All integers are little-endian. `u24` is an integer of 3 bytes. A recording id is the start time in Unix seconds, UTC.

## Discovery

The recorder advertises the service `504C` and manufacturer data for the company id `0x005D`. After the company id follow 23 bytes:

| Offset | Type | Meaning |
| --- | --- | --- |
| 0 | u8 | 2, the length of the project code |
| 1 | u16 | Project code: 881 or 883 for a Note Pro |
| 3 | u8 | 4, the length of the version |
| 4 | char | `V` |
| 5 | u24 | Firmware build, for example 67585 |
| 8 | u8 | 8, the length of the serial number |
| 9 | 8 bytes | Serial number, two digits in each byte |
| 17 | u8 | Unknown |
| 18 | u16 | Protocol version, 20 |
| 20 | u8 | Unknown |
| 21 | u8 | 1 when the next byte is valid |
| 22 | u8 | 1 when the recorder belongs to an account, otherwise 0 |

When byte 21 is not 1, the driver connects only with `IfUnregistered::Register`, because the first account that connects becomes the owner. No recorder was seen that advertises this.

The service `1910` of the connection is not in the advertisement, so a scan that filters by it finds nothing.

The recorder stops advertising while a phone is connected. A sleeping recorder can be missing from a scan until somebody uses it.

With Find My paired, the recorder also sends the advertisements of Find My, from another address. macOS shows them as a second peripheral with the name `Plaud Note Pro` and the company id `0x004C`. They continue while a phone is connected, so a recorder that shows only these is in use by another device.

Builds from 65536 on are packed versions: 67585 is 1 × 65536 + 8 × 256 + 1, which Plaud's app shows as V1.8.1.

## Connection

| Item | UUID |
| --- | --- |
| Service | `00001910-0000-1000-8000-00805f9b34fb` |
| Notify, recorder to phone | `00002bb0-0000-1000-8000-00805f9b34fb` |
| Write, phone to recorder | `00002bb1-0000-1000-8000-00805f9b34fb` |

The MTU must be at least 244. Ask for 517 where the platform lets you. The notify characteristic cannot be read. Write with a response.

Some Android phones refuse the first attempts at once, with GATT status 62, 133, or 147. The driver tries up to 6 times, 400 ms apart, for 15 seconds each.

### Key exchange

Key packets are not encrypted:

| Offset | Type | Meaning |
| --- | --- | --- |
| 0 | u16 | Type |
| 2 | u8 | Number of packets |
| 3 | u8 | Index of this packet, from 0 |
| 4 | up to 100 bytes | A part of the data |

1. The phone sends the signature of the serial number with type `0xFE10`. The [account service](account.md) makes it. The recorder checks it, and closes the link when it is wrong.
2. The recorder answers with type `0xFE11` to ask for the public key, or skips to step 4 when it knows the key.
3. The phone sends the account's public key as PEM text with type `0xFE12`, in at most 507 bytes.
4. The recorder sends 256 bytes with type `0xFE12`, in packets that can arrive in any order. The phone decrypts them with the account's private key (RSA, PKCS#1 v1.5).

The result has 80 bytes:

| Offset | Size | Meaning |
| --- | --- | --- |
| 0 | 32 | Key |
| 32 | 12 | Nonce |
| 44 | 12 | Additional authenticated data |
| 56 | 24 | `PLAUD.AI`, encrypted with the three values above, as a check |

From here on, every packet in both directions is the ChaCha20-Poly1305 encryption of a sequence number (u32) and a frame. The key, the nonce, and the additional data stay the same for the whole connection. This weakens the cipher, and the recorder allows nothing else. Each side counts its own packets. A new connection gets new keys.

### Account

The phone sends command 1 with the bytes `02 00 00` and the account id, padded with the character `0` to 32 bytes. The recorder closes a link that has not named an account after 15 seconds. It does not answer the account of somebody else.

The first account that connects to a recorder without an owner becomes its owner. The driver therefore refuses to connect to such a recorder unless the application chose to register it.

The phone then sets the clock with command 4 on every connection, because recordings get their ids from it.

The driver allows 3 seconds for the first answer to the signature, 4 for the keys, and 5 for the account. It starts the whole connection again after 2 seconds: twice after silence or a lost link, and once after silence to command 1.

## Frames

| Type | Layout | Use |
| --- | --- | --- |
| 1 | `01`, command u16, payload | Requests, replies, events |
| 2 | `02`, recording id u32, offset u32, length u8, data | Parts of a recording |

The recorder ignores a command that it does not know, so every request needs a time limit. The driver uses 4 seconds, and 5 for the start of a transfer. An event can arrive between a request and its reply.

## Commands

Offsets count from the start of the frame. The payload starts at offset 3.

| Request | Purpose | Request payload | Reply |
| --- | --- | --- | --- |
| 1 | Name the account | See above | 1: status u8 @3 (0 is accepted), protocol u16 @4, UTC offset hours i8 @6 and minutes i8 @7, version letter @12, build u24 @13 |
| 3 | Read the state | none | 3: id of the active recording u32 @11, or 0. Find My token u8 @15, 1 when present |
| 4 | Set the clock | time u32, UTC offset hours i8, minutes i8 | 4: the same values |
| 6 | Read the storage | none | 6: free bytes u64 @3, total bytes u64 @11 |
| 8 | Read or write a setting | 1 to read or 2 to write u8, setting u16, value u32 for a write | 8: setting u16 @3, value u32 @5 |
| 9 | Read the battery | none | 9: charger connected u8 @3, percent u8 @4 |
| 10 | Turn the access point on | 0 u8, password of 8 ASCII bytes | 10: status u8 @3, password @4. See [Wi-Fi](#wi-fi) |
| 13 | Turn the access point off | 0 u8 | 13: status u8 @3 (0 is success, 1 when it was off) |
| 20 | Start a recording | `01 00` | 20: recording state |
| 21 | Pause | id u32, 0 u8 | 21: recording state |
| 22 | Resume | id u32, 0 u8 | 22: recording state |
| 23 | Stop | `01 00` | 23: id u32 @3, file exists u8 @8, size u32 @9 |
| 26 | List the recordings | request number u32, start u32, 0 u8 | 26: recording list |
| 28 | Send a recording | id u32, start offset u32, end offset u32 | 28: id u32 @3, status u8 @7 (0 is accepted) |
| 29 | Stop sending | none | 30, without a payload |
| 30 | Delete a recording | id u32 | 31: id u32 @3, status u8 @7 (0 is success) |
| 103 | USB disk | 0 turns it on, 1 turns it off | 103: the same byte @3. Applies from the next cable connection |
| 107 | Set the name | 32 bytes: up to 31 bytes of UTF-8, then zeros | 108: name @3 |
| 108 | Read the name | none | 108: name @3 |
| 128 | Remove the Find My pairing | none | none, the recorder restarts |

The reply to command 3 does not tell a paused recording from a running one. It has at least 16 bytes, and the reply to command 23 at least 13. The driver rejects shorter replies, because a missing byte must not read as zero.

### Recording state

Replies 20, 21, and 22 have the id (u32 @3), the size (u32 @7), and a status (u8 @11):

| Status | Start and resume | Pause |
| --- | --- | --- |
| 0 | The recording runs | The recording is paused |
| 1 | The storage is almost full | It was paused already |
| 2 | A computer uses the USB disk | The id is not the active recording |
| 3 | The microphone did not start | No recording is active |
| 4 | A recording runs already | |
| 6 | The id is not the paused recording | |
| 7 | The battery is empty | |
| 8 | The recorder updates its firmware | |

A running recording continues when the link drops. A paused one ends and is saved. A recording that starts stops a transfer over Bluetooth, but not one over Wi-Fi.

### Recording list

Reply 26 repeats the request number (u32 @3), then has the number of all recordings (u16 @7), the index of its first entry (u16 @9), and entries of 10 bytes from offset 11: id u32, size u32, and two bytes with an unknown meaning. The oldest recording comes first. A long list takes several frames.

The recorder does not answer while a recording is active or while a computer uses the USB disk. Nothing else reports the USB disk. The driver checks for an active recording first, and reports a missing list as `Refused`.

### Settings

| Setting | Meaning | Values | Firmware build |
| --- | --- | --- | --- |
| 27 | Find My | 0 off, 1 waits for pairing, 2 paired, 3 paired but stopped | any with a token |
| 32 | Recording mode | 0 normal, 1 low power, 2 automatic | 65792, automatic from 66304 |
| 49 | Beacon that wakes the application | 0 off, 1 on | any |

The value `0xFFFFFFFF` means that the firmware does not have the setting.

## Transfers

1. The phone sends command 28 with the id, a start offset, and the size of the file as the end offset.
2. The recorder sends frames of type 2. Each offset continues the file.
3. A frame of type 2 with the offset `0xFFFFFFFF` ends the data. Its data byte is 1 when the range is complete.
4. Event 29 with the id follows a complete range.
5. The phone sends command 29, also after a complete transfer and after an error. Whatever was on its way arrives before the reply.

An interrupted transfer continues from any offset. The driver gives up after 10 seconds without data.

An end offset of 0 on the active recording is live audio: the recorder sends the file while it grows, and ends it when the recording pauses or stops. Other commands work at the same time. The first bytes are the same header as in a [finished file](recordings.md).

## Wi-Fi

The recorder can open an access point and send recordings much faster than over Bluetooth. Bluetooth stays connected all the time and answers commands during a transfer.

The facts in this section were measured on one Note Pro with firmware V67585, except where the text says "inferred". Other firmware was not tried. The emulated board has no Wi-Fi.

### Access point

1. The phone chooses a password of 8 characters and sends it with command 10. The recorder cuts a longer one.
2. The recorder answers within 50 ms. Status 0 means that it accepts. The same frame arrives again after about 2.8 seconds, when the network is on.
3. The phone joins the network `Plaud` and the last four digits of the serial number, with WPA2. No reply contains this name. The rule is inferred, and the recorder that we used followed it. The recorder has the address 192.168.43.1 and gives the phone one by DHCP.
4. After the transfer, the phone sends command 13. Event 141 follows after about 1.5 seconds.

Until event 141, the access point is still closing:

- Command 10 gets status 4, as it does while an access point is on, and the recorder ignores the new password. The driver then sends command 13, waits for event 141, and asks again.
- Command 28 gets status 0, but the recorder drops the transfer at once with frame 30. The driver therefore waits for event 141 before it uses Bluetooth for a file.

The recorder slows Bluetooth down while its access point is on. An iPhone and an Android phone were fast again within 5 seconds, and a Mac within 1. On Linux the link stayed at 4 KB/s instead of 65, for as long as we watched (74 seconds). A new link was fast. Before a transfer of 40 KB or more, the driver therefore waits up to 5 seconds for a fast reply, and then connects again.

An access point turns itself off, and event 141 reports it. It went off about 60 seconds after a phone had left both the network and Bluetooth (inferred from the times in a log). One that nobody joined was still on after 3 minutes while Bluetooth was connected.

### Connection

The recorder is the client. It opens a WebSocket to port 8081 of the phone, with the request `GET // HTTP/1.1`, and tries again until somebody listens. It got through 0.1 to 2.2 seconds after the phone had joined and listened. No command for another port is known.

A firewall on the phone or computer must let this connection in.

Each message in either direction is one binary WebSocket message. It is the AES-256-GCM encryption of a sequence number (u32) and a packet, with the key, the nonce, and the additional data of the Bluetooth connection. Bluetooth uses ChaCha20-Poly1305 with the same three values. Each side counts its messages on this connection from 1.

[Another project](https://codeberg.org/treeshaker/aPlaud) reports ChaCha20 here for its Note Pro. We could not confirm that. The driver would then continue over Bluetooth.

| Offset | Type | Meaning |
| --- | --- | --- |
| 0 | u24 | Size of the packet |
| 3 | u8 | Version. The recorder sends 2 and accepts 1 |
| 4 | u16 | Command |
| 6 | u16 | Size of the JSON text |
| 8 | text | JSON |
| after it | bytes | Data |

| Command | Direction | JSON |
| --- | --- | --- |
| 2 | From the recorder, each second until command 1 | `token`, `pVer` 20 |
| 1 | To the recorder | `token` with the account id, padded with the character `0` to 32 bytes, and `stamp` with the time in Unix seconds. The answer has `status` 0 |
| 3 | From the recorder, every 5 seconds | `charging`, `volume` with the battery percentage, `voltage` in millivolts |
| 11 | To the recorder | `uid`, `start`, `single`. The answer has `uid`, `status`, `count`, `offset`, and the entries of a [recording list](#recording-list) as data. The driver does not use it |
| 12 | To the recorder | `session` with the recording id, `scene` 1, `start` and `end` offsets. The answer has `status`: 0, or 10 for an unknown recording |
| 13 | From the recorder | `session`, `offset`, `length`, and `last`, which is 1 in the final packet. The data has up to 8,624 bytes |
| 15 | To the recorder | `session`, `scene`. Stops a transfer. The next command 12 on the same connection worked. The driver closes the connection instead, which worked as well |
| 0 | From the recorder | `cmd` and `code`, for a command that it refuses |

### Transfer

The bytes are the same encrypted file as over Bluetooth, and a transfer can start at any offset. Both ways can therefore continue a file that the other one began. The packets have no checksum of their own, but the encryption detects damage.

| | Bluetooth | Wi-Fi |
| --- | --- | --- |
| Speed | 65 to 83 KB/s | about 1.7 MB/s |
| Time before the first byte | under 1 second | 12 to 23 seconds, most of it for joining. The longest join on a Mac took 28 |

One connection carries several recordings, one command 12 after the other. Each further small one took about 0.15 seconds. The connection also survived 12 seconds without a command, apart from the heartbeats. After the connection was closed, the recorder opened a new one on the same network within 3 seconds. `download_all` uses this: it turns the access point on once and sends one command 12 for each recording. When Wi-Fi fails, Bluetooth copies the rest of the current recording and all later ones.

The driver uses Wi-Fi for a recording of any size when the application supplied a `Hotspot`. Whenever Wi-Fi fails, the driver turns the access point off, leaves the network, and continues over Bluetooth from the last byte. If a recording has started in the meantime, it reports `Busy`, because Bluetooth carries no file then. If port 8081 is taken, the driver uses Bluetooth and does not touch the network.

## Events

| Command | Meaning |
| --- | --- |
| 9 | The battery level or the charger changed |
| 19 | Unknown. When the byte at offset 7 is 1, the recorder wants the first 7 bytes back |
| 20 to 23 | Somebody started, paused, resumed, or stopped a recording. Same layout as the reply |
| 29 | A transfer is complete |
| 138 | The recorder asks whether the application is there. Without the answer 138 with `FF 08`, it disconnects |
| 141 | The access point is off. Four zero bytes follow |
