---
name: ios-agent-local-resigning
description: An unlocked Mac desktop keychain and a valid profile do not guarantee that mobilecli can re-sign its real-device XCTest runner.
---

## Symptom

`mobilecli apps install --force-resign` failed while signing `Testing.framework` with `errSecInternalComponent`. Launching the installer with `open -a Terminal` returned no shell output even though the installer had finished with an error.

## Cause

The failure was in the Mac re-signing step, before device installation. The background CLI and the Aqua terminal reported different keychain lock states. The installer also failed in the unlocked desktop session, so a locked desktop keychain alone did not explain it. The specific reason for the mobilecli signing error was not established.

## Fix

Read the dedicated Terminal window's accessibility text to obtain the actual installer result. Check the local IPA digest, device provisioning, certificate trust, and which profile certificate matches a valid local signing identity. In the desktop session, unpack a fresh copy of the verified IPA, embed the matching profile and use `/usr/bin/codesign` with the explicit identity to sign nested code inside-out, then the runner with its profile-permitted app and development entitlements. Verify the signature before using `xcrun devicectl device install app`. This did not require a redownload or a keychain access-control change.

## Verification

`codesign --verify --deep --strict` succeeded, `devicectl` reported the expected runner bundle installed, and `mobilecli agent status` reported version 1.0.25. A separate device-side check opened Settings and read the Wi-Fi Calling detail page's switch via the accessibility tree without screenshots or changing the setting.
