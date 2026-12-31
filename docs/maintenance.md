# Recorder maintenance

Call `PlaudRecorder::maintenance_capabilities()` or await
`GensparkRecorder::maintenance_capabilities()` to see what the driver can request. The recorder can change
state between discovery and a command, so the driver checks the preconditions
when you call it. Neither driver uses repeated deletions to format storage or
restore factory settings.

## Plaud Note Pro

The following limits are inferred from the [protocol 20 observations](plaud/protocol.md)
on a Note Pro and emulated V67585 firmware, and from Plaud's support articles.
We did not perform destructive operations on a physical recorder for this assessment.

| Operation | Evidence and driver support |
| --- | --- |
| Unbind the owner | [Plaud's app can unbind a device](https://support.plaud.ai/hc/en-us/articles/63429895998617-Unbind-a-device-from-your-account). **This erases unsynced recordings.** We have no verified command for changing account ownership, so the driver does not offer it. |
| Format storage | The protocol documents storage statistics and individual file deletion. Neither establishes a format command. The driver does not offer formatting. |
| Reset Find My | The driver requires an idle recorder. The restart ends the connection. |
| Factory reset | We have no verified command to restore factory settings. Command 128 removes the Find My pairing and restarts the recorder. It does not establish support for factory reset or ownership changes. |
| Grant or revoke another user's device access | [Plaud documents one account at a time](https://support.plaud.ai/hc/en-us/articles/52138076770841-Can-Plaud-Note-Pro-be-shared-by-multiple-users). Switching accounts requires unpairing. We found no way to grant another account access and later revoke it while retaining ownership. The driver offers neither operation. Do not share credentials or serialized sessions. |

## Genspark SecondBrain Note

These restrictions come from the [driver and simulator](genspark/verification-results.md).
See the [command replies](genspark/recordings.md#deleting) for the protocol evidence.

- Formatting requires an idle recorder. It erases even recordings you have never downloaded.
- Unbinding and factory reset require SKU 602, protocol 24, a registered owner,
  an idle recorder and a fresh, empty recording list. Either operation closes
  the connection on success.
- The driver has no operation to grant or revoke another user's access.

A missing reply can mean the command took effect. Check the recorder before
retrying an operation that returned `UnknownOutcome`.
