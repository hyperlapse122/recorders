# Plaud Note Pro: verification results

This page separates what a recorder did from what only a simulation did. The code in this repository ran on December 31, 2026. The older observations come from three earlier setups that spoke the same protocol.

## This repository with a physical recorder, December 31, 2026

One registered Note Pro with firmware V67585, on a Mac with macOS 27.4, an iPhone, a Linux computer, and a Samsung phone with Android 17 (API level 37). The Rust columns are `recorders-desktop`. The Swift columns are the bindings and `CoreBluetoothRadio` from `examples/apple`. The Kotlin column is the bindings and `AndroidBluetooth` from `examples/android`. Each column is one run of one program.

| Feature | Rust, macOS | Swift, macOS | Swift, iPhone | Rust, Linux | Kotlin, Android |
| --- | --- | --- | --- | --- | --- |
| Find, connect, authenticate | Passed | Passed | Passed | Passed | Passed |
| Status, settings (read), firmware lookup | Passed | Passed | Passed | Passed | Passed |
| Start, pause, resume, stop | Passed | Passed | Passed | Passed | Passed |
| Live audio of 7.9 seconds, on Linux and Android 396 packets, with the same packets as the start of the download | Passed | Passed | Passed | Passed | Passed |
| List, with exactly the new recording | Passed | Passed | Passed | Passed | Passed |
| Cancel a download, then finish it | Passed | Passed | Passed | Passed | Passed |
| A second full download, with the same bytes | Passed | Passed | Passed | Passed | Passed |
| Delete the new recording, and leave the 11 others in the list | Passed | Passed | Passed | Passed | Passed |
| Disconnect, connect again | Passed | Passed | Passed | Passed | Passed |

- The recordings had about 30 seconds, and ffmpeg decoded them completely. Nobody rated the sound.
- A connection took 2 to 5 seconds after the scan.
- The cancelled downloads in the table had only 208 bytes. A recording of 42 minutes (10.7 MB) was therefore cancelled at 30 percent, continued on a new connection, cancelled at 60 percent, and finished, with Rust on the Mac and on Linux, with Swift on the iPhone, and with Kotlin on Android. Each part continued where the last one had ended. Every file equals a full download, which took 149 seconds (72 KB/s) on the Mac, 164 seconds (65 KB/s) on Linux, and 129 seconds (83 KB/s) on Android. ffmpeg decoded the files of the Mac and of Linux without an error.
- The account signed in on the Mac and on Linux. The Swift and Kotlin runs restored a saved account.
- Before the first run, no scan found the recorder, because an Android app was connected to it. It advertised again after its owner had removed that app. See [Discovery](protocol.md#discovery).

### Wi-Fi

The same recorder and computers, on the same day. The recording has 10,728,448 bytes, which is 42 minutes. "Identical" means that the finished Opus file has the same SHA-256 as the copy that the Mac made over Bluetooth alone in 147 seconds.

| Procedure | macOS | Linux | iPhone | Android |
| --- | --- | --- | --- | --- |
| Copy the recording over Wi-Fi in one go | 27 and 32 seconds, identical | 23 seconds, identical | | |
| Cancel at 40 percent (on the Mac at 30 and 70), then continue over Wi-Fi | Identical | Identical | Identical | Identical |
| Time of a cancelled part and of the last part | 22 to 24 seconds | 16 and 24 seconds | 20 and 19 seconds | 15 and 18 seconds |
| Use Bluetooth on the same link afterwards | 62 KB/s | Slow, then 60 to 66 KB/s on the new link that the driver made | Status replies were fast again | 74 KB/s |

Only on the Mac:

- Wi-Fi to 30 percent, Bluetooth to 45 percent, and Wi-Fi for the rest gave an identical file.
- With port 8081 in use by another program, the download started over Bluetooth after 0.3 seconds. The network did not change.
- The process was killed on the recorder's network after 379,456 bytes. The next process left that network with `desktop_recover_network`, continued from there, and the file was identical. No recovery record and no saved network remained.
- Recordings of 13 KB stayed on Bluetooth.

Only on Linux:

- With the firewall closed for port 8081, the recorder could not connect. The driver gave up after 15 seconds and continued over Bluetooth. The first version of the driver failed here, and [Access point](protocol.md#access-point) explains why.
- With the firewall open, the computer was back on its earlier Wi-Fi network after each run. No temporary profile remained, and the default route stayed the wired one.

The Mac and Linux used a wired internet connection. The iPhone and Android runs used the platform code of `examples` in a small test application.

On Linux, we also cancelled a download at the moment when the driver closed the slow link. The driver finished the new link in 4 seconds and returned `Cancelled`, and the recorder answered on it in 0.12 seconds.

Not tested over Wi-Fi with a physical recorder: Windows, a person who declines the network, a Bluetooth link that ends during the transfer, the driver during a recording, other firmware, and a second Note Pro. The simulator covers these failures, except for Windows and other hardware. A raw client, not the driver, showed that a transfer goes on when a recording starts.

### Several recordings in one Wi-Fi connection

January 3, 2027, with one registered Note Pro and a Mac with macOS 27.4 whose only internet connection was Wi-Fi. This was one run of a temporary program that used the driver's code for the access point and the connection.

| Step, in this order, without leaving the network | Observed |
| --- | --- |
| Turn the access point on, join, and finish the handshake | 21.3 seconds, 18.9 of them for joining |
| Copy recordings of 5,632, 13,312, and 13,312 bytes on one connection | 0.25, 0.15, and 0.16 seconds |
| Copy 10,728,448 bytes on the same connection | 20.3 seconds (0.5 MB/s, slower than in the runs above, and we do not know why) |
| Send nothing but heartbeats for 12 seconds, then copy the first recording again | The same bytes, in 0.07 seconds |
| Stop the large recording after 2,690,688 bytes with command 15, then copy the first one again | The same bytes, in 0.14 seconds |
| Close the connection, accept a new one, and copy the first recording again | The handshake took 2.3 seconds, then the same bytes in 0.06 seconds |
| Turn the access point off and leave | 1.9 seconds. The Mac returned to its earlier network |

All four files had valid page checksums. The three small ones were identical to copies that the driver made over Bluetooth. 
On the same day and setup, one run of `Recorder::download_all` with six recordings:

| Step | Observed |
| --- | --- |
| The first recording, 5,632 bytes, including the access point and the join | Complete after 26.1 seconds |
| 13,312 bytes | 0.5 seconds later |
| 10,728,448 bytes | 12.0 seconds later |
| 13,312, 16,384, and 16,384 bytes | 0.06, 0.07, and 0.4 seconds later |
| Return to the earlier network and check all files | 2.4 seconds, so 41.4 seconds for the whole call |
| Call it again with the same folder | 0.7 seconds, without a transfer |

The five small copies were identical to copies over Bluetooth, which took 1.7 seconds together. The Mac returned to its earlier network. Not tested with `download_all` on a recorder: other systems, a Wi-Fi failure between two recordings, and a cancellation. The simulator covers the last two.

### Not tested

Not tested with this code on a physical recorder: Windows, the button, a lost link, changes of settings or the name, registration, Find My, and the USB disk.

## Physical recorder, December 27, 2026

One registered Note Pro with firmware V67585 and protocol 20, used from a Mac, one Android phone, and one iPhone. Empty cells were not tested.

| Feature | Mac | Android | iPhone |
| --- | --- | --- | --- |
| Advertisement, key exchange, account | Passed | Passed | Passed |
| State, battery, firmware, storage | Passed | Passed | Passed |
| Start, pause, resume, stop | Passed | Passed | Passed |
| Events of the button | Passed | | |
| List, with a new recording | Passed | Passed | Passed |
| Download | Passed | Passed | Passed |
| Continuous offsets, size, and page checksums of a download | Passed | | |
| Playback or decoding | Passed | Passed | Passed |
| Disconnect | Passed | Passed | Passed |
| Connect again | Passed | Passed | |
| Restore the account after a restart | | Passed | Passed |

Three connections in a row worked from the Mac. Playback means that the position advanced or that ffmpeg decoded the file. Nobody rated the sound.

What this run settled:

- The replies to commands 3 and 23 have at least 16 and 13 bytes. The recorder worked with a client that rejects shorter ones.
- A downloaded file had a second Ogg stream. Android failed to prepare or to decode files with two streams. Files with only the audio stream played on both phones.
- The notify characteristic does not have the read property.
- One scan missed the recorder until its owner used it. Sleep or another connected phone can be the reason.

Not tested in these earlier runs: writing settings, the name, deletion, registration, Find My, USB disk, live audio, recovery after a lost link or an interrupted download, lost replies, and other firmware.

## Firmware V67585 on an emulated board, December 30, 2026

The unmodified application of the recorder ran on emulated hardware, with a replacement for the ROM of the chip and without a real radio, microphone, or Wi-Fi. The replies came from the application.

| Feature | Result |
| --- | --- |
| Advertisement with the stored serial number | Passed |
| A signature that the account service did not make | The application closes the link |
| Session with the owner's account: status, recording, pause, button, list, download, deletion, name, charger, connect again | Passed |
| Live audio | Passed |
| Recovery after a lost link | Passed |
| 45 recordings in one session | Passed |

The application reads the battery every 30 seconds, so an event about it can be late. The board does not reproduce the timing of a radio.

On December 31, 2026 the driver of this repository repeated the session with the owner's account, was refused with a signature that the account service did not make, and got no reply from a halted processor. See [Results](firmware.md#results).

## Account service, December 30, 2026

An owner's session went from the global origin to a regional one, as [Account](account.md) describes. The firmware lookup with the installed build V67585 returned V67585 again.

## Simulator

The tests of `recorders-plaud` drive the driver through the public API against the simulator. They cover what the physical runs did not: for Wi-Fi a declined network, a broken or silent connection, damaged messages, a lost Bluetooth link, a recording that starts, strangers on the port, and a network that cannot be restored, and for Bluetooth lost, repeated, and damaged packets, silence, lost replies, a lost link, a wrong key, a refused registration, the button during a download, and settings. The simulator shares the wire codecs with the driver. Fixed byte vectors check these codecs on their own.

The simulator proves how the driver reacts. It does not prove that a recorder behaves like it.
