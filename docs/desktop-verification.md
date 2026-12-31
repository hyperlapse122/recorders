# Desktop verification

These are the runs with a real recorder, a SecondBrain Note (SKU 602, protocol 24), and in the first two sections also a Plaud Note Pro. Except for these two sections, they used the same system interfaces and the same Wi-Fi decisions as `recorders-desktop`, but not this version of its code.

Not measured with a real recorder:

- anything on Windows
- on Linux, this version with an idle Wi-Fi adapter, a cancelled join, or a process that ends during a Wi-Fi transfer
- on macOS, a transfer that starts while the Mac is on another Wi-Fi network, and the change to Bluetooth after a failed join

## This version, macOS

December 31, 2026, on macOS 27.4 on arm64, as an app bundle with an ad-hoc signature. The internet connection was wired and the Wi-Fi adapter was idle.

| Procedure | Observed |
| --- | --- |
| Connect, record, transfer over Bluetooth, disconnect, and connect again | Passed with a [Plaud Note Pro](plaud/verification-results.md) and a [SecondBrain Note](genspark/verification-results.md) |
| Transfer 816,000 bytes over Wi-Fi, three times | 20 to 34 seconds each, with files identical to the Bluetooth copy. The adapter was idle again afterwards. |
| Cancel a Wi-Fi transfer at 280,000 bytes | Bluetooth came back, and the transfer continued over it. |
| Transfer 10.7 MB over Wi-Fi from a Plaud Note Pro, and kill the process on its network | See [its results](plaud/verification-results.md#wi-fi) |

## This version, Linux

December 31, 2026, on x86_64 with BlueZ and NetworkManager. The internet connection was wired, and the Wi-Fi adapter was connected to another network.

| Procedure | Observed |
| --- | --- |
| Connect, record, transfer over Bluetooth, disconnect, and connect again | Passed with a [Plaud Note Pro](plaud/verification-results.md) and a [SecondBrain Note](genspark/verification-results.md) |
| Transfer 816,000 bytes over Wi-Fi, twice | 31 and 20 seconds, with files identical to the Bluetooth copy |
| Cancel a Wi-Fi transfer at 280,000 bytes | The transfer continued over Bluetooth, on a new connection. |
| Look at the adapter after each program had ended | It was back on the earlier network. No recovery record and no temporary profile remained, and the default route was the wired one. |
| End the process during a Bluetooth transfer | The recorder could be found and connected again. |

## Linux

x86_64 with BlueZ and NetworkManager.

### Bluetooth

| Procedure | Observed |
| --- | --- |
| Read the signal strength after the scan stopped | No recorder found, although BlueZ reported its advertisements. BlueZ clears the signal strength when a scan stops. Read before the stop, the recorder was listed each time. |
| Connect through BlueZ's own GATT client | BlueZ reached the recorder over classic Bluetooth, where the protocol does not exist. An LE socket on the ATT channel connected, without root. |
| Close the socket | BlueZ kept the link, and the recorder stayed unreachable for others. It was released after a `Disconnect` call to BlueZ. |
| Record 5 seconds and transfer 10,160 bytes | The size and the CRC-32 matched the recorder's list. |
| Lose the link for more than three minutes, then connect | Every attempt failed while the client kept the old device, because BlueZ forgets an unpaired device soon after its link ends. |
| Connect to a device that BlueZ forgot, with a new scan first | The first attempt connected after 6.3 seconds. |
| Walk away during a recording and return | The link came back 92 seconds after the loss, and live audio resumed. |
| Transfer 258,760 bytes at about -80 dBm | The link ended before the transfer did. A file of 206,800 bytes took 22 seconds near the computer. |

### Wi-Fi with an idle adapter

The internet connection was wired.

| Procedure | Observed |
| --- | --- |
| Transfer three recordings of 9,360 to 12,240 bytes | The adapter joined, received slightly more than the file size, and disconnected. Two files were compared with a Bluetooth copy and were identical. The default routes did not change. |
| Transfer 206,800 bytes | 17 seconds |
| Cancel during the join | Reported after 2.2 seconds. The adapter, the temporary profile, and the record were clean. |
| Kill the process during the join, then recover | The record and the profile were still there, and recovery removed both. |

### Wi-Fi with a connected adapter

| Procedure | Observed |
| --- | --- |
| Transfer 39,400 bytes | The adapter was back on the earlier network about 2.5 seconds after it had joined the recorder. |
| Pick another network during the transfer | The picked network was still connecting when the recorder's was released. A version that looked only at finished connections returned to the earlier network. The present decision counts both, and the picked one stayed. |
| Kill the process on the recorder's network, then recover | The computer returned to the earlier network. A network that was picked before the recovery stayed. |
| Lose the Wi-Fi link after 36,047 of 88,160 bytes | The transfer finished over Bluetooth with an identical file, and the earlier network was restored. |

## macOS

macOS 27.4 on arm64, as an app bundle with an ad-hoc signature.

| Procedure | Observed |
| --- | --- |
| First scan of a new bundle | It continued after the user allowed Bluetooth 13 seconds into the prompt. Without an answer it ended with a permission error after 60 seconds. |
| Connect, disconnect, and connect again | The second connection took 5 seconds, including a new scan. Without the scan it never connected, because btleplug forgets a peripheral when its link ends. |
| Transfer three recordings over Bluetooth | A file that Linux had also transferred was identical. |
| Join from a program that a terminal started | It failed each time, because macOS hid the names of the networks. |
| Join with a single scan | It failed, because the recorder's network was not on yet. An 88,160 byte transfer needed a second scan. |
| Transfer 39,400 bytes over Wi-Fi, started with `open` | 30 seconds in all, with an identical file. No record and no saved network remained. |
| Return to the earlier network with its saved password | macOS opened a keychain prompt. The crate therefore only leaves, and macOS chooses the next network. |
| Kill the process on the recorder's network, then recover twice | The first recovery took 0.6 seconds. The second changed nothing. |
| Interrupt a Wi-Fi scan | The process ended 12.9 seconds later, because CoreWLAN cannot interrupt a scan. The Mac was not on the recorder's network, and no record remained. The recorder advertised again 102 seconds after the Wi-Fi request. |
| Interrupt a transfer that had just started | The process ended 0.6 seconds later, equally clean. |

## Repeat the runs

Use a computer and networks that you may switch.

1. Scan and connect, transfer a file over Bluetooth, disconnect, and connect again in the same process.
2. Transfer the same file over Wi-Fi into a new folder and compare the bytes. Do it once with an idle Wi-Fi adapter and once while it is connected.
3. Check that the earlier network is back. On macOS, check only that the Mac left the recorder's network.
4. Cancel during the join and during the transfer. Check the network, the temporary profile, and the record.
5. Kill the process on the recorder's network. Call `desktop_recover_network` twice from a new process.
6. On Linux, check that another host can connect after the disconnect.

Keep serial numbers, addresses, and recordings out of shared logs.
