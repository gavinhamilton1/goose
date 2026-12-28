# Gosling for Android (prototype)

A Kotlin and Jetpack Compose app over the shared Rust core in `crates/goose-mobile`.
It does what the [iPhone app](../ios/README.md) does: pairs with a laptop, chats
with goose there, asks before running tools, and can stop a reply. See the
[plan](../../../MOBILE_COMPANION_PLAN.md).

**Not for real use yet:** a paired phone gets the full agent, with no roles,
biometric step-up or audit log. Leaving the app can end a running task.

Needs Android 12 or later on a 64-bit ARM phone or emulator.

## Run it in an emulator

Install NDK `27.0.12077973` from Android Studio's SDK Manager. Open this folder in
Android Studio and press Run. Gradle builds the Rust core first, through
`build-core.sh`. Start the relay and share a folder as described for the iPhone
app, then let the emulator reach the relay:

```bash
adb reverse tcp:8797 tcp:8797
```

From the command line, `./gradlew installDebug testDebugUnitTest` builds, installs
and runs the unit tests.

## Layout

- `PhoneIdentity.kt`: the hardware-backed key. Phones without one are refused;
  debug builds make an exception for the emulator.
- `Session.kt`: the pairing, connection and conversation.
- `PairingScreen.kt`, `ChatScreen.kt`: the screens.

Scanning uses Google Play services, so the app needs no camera permission. It also
means Google's on-device scanner sees the pairing code. That code works once, for
two minutes, and still needs approval on the laptop.
