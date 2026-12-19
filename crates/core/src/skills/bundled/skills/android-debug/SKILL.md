---
name: android-debug
description: Connect Android phones over wireless debugging or USB with adb, install and replace apps, and operate the screen. Use it before pairing or reconnecting a phone, installing an APK, or tapping and typing on a device.
---

# Android devices with adb

## Pair once, connect many times

Wireless debugging uses two different ports. Both change.

| Step | Port | When |
| --- | --- | --- |
| `adb pair IP:PAIR_PORT CODE` | shown in the phone's pairing dialog, valid while it is open | Once per computer and phone |
| `adb connect IP:PORT` | shown on the Wireless debugging page | After each reconnect |

- A phone that was paired does not need a new code because it went offline, its port changed, or wireless debugging was turned off and on. Pair again only when the user removed this computer on the phone, revoked the authorizations, or `~/.android/adbkey` changed.
- Find the current port with `adb mdns services`: `_adb-tls-connect._tcp` is the connect port, `_adb-tls-pairing._tcp` the pairing port. adb often connects by itself within a few seconds.
- A paired phone missing from that list has wireless debugging off, is asleep, or is on another network. Ask the user to turn wireless debugging on. Do not ask for a pairing code, and do not scan its ports.
- Use the full ID from `adb devices -l` with `-s`. An ID like `adb-SERIAL-xxxxxx._adb-tls-connect._tcp` stays the same when the port changes.

After the first connection, save the phone in global memory: name, model, serial number, and that it connects with wireless debugging. Do not save pairing codes or ports.

## Install an app

- `adb install -r FILE.apk` keeps the app's data.
- `INSTALL_FAILED_UPDATE_INCOMPATIBLE` means the installed app was signed with another key. Replacing it needs `adb uninstall`, which deletes the app's data, such as its sign-in and local messages. Ask the user first, unless they already agreed to lose that data. `pm clear` deletes it too.
- Never chain an uninstall to a failed install, as in `install || uninstall`. An install also fails when the phone disconnects or is full.
- `adb uninstall` prints `Success` too. Wait until the install itself has finished, then check `adb shell dumpsys package PACKAGE | grep -E 'versionName|lastUpdateTime'` before starting the app.
- Before a long build, check that the JDK has a compiler (`$JAVA_HOME/bin/javac`) and that the APK will contain the phone's ABI (`adb shell getprop ro.product.cpu.abi`).

## Operate the screen

- Read the elements before each action: the device tools' element list when they are available, otherwise `adb shell uiautomator dump`. It gives texts and positions and costs far less than a screenshot. Take a screenshot only when the elements do not show what you need.
- Act on the element that is on the screen. Reading the app's source code to find a button is rarely needed.
- To fill a field, use a tool that replaces its whole text. `adb shell input text` adds to what is there and can lose characters in web views. Read the field back before submitting.
- The keyboard moves and covers elements. Read the elements again after it opens or closes.
- With two phones, decide which account and text belongs to which one before typing.
- A black or empty screenshot comes from a protected window or a screen that is off. Use the elements instead.
