# Gosling for iPhone (prototype)

A SwiftUI app over the shared Rust core in `crates/goose-mobile`. It pairs with a
laptop and shows the same chats as goose Desktop there. Whatever happens in an open
chat appears on both, and either can answer an approval or stop a reply.
See the [plan](../../../MOBILE_COMPANION_PLAN.md).

goose keeps working while the app is away, and the app reopens the last chat.

**Not for real use yet:** a paired phone can have goose do anything on the laptop,
with no roles, biometric step-up or audit log.

## Run it in the Simulator

Open `Gosling.xcodeproj` and press Run. Xcode builds the Rust core first, through
`build-core.sh`. Then start the relay:

```bash
cd services/remote-relay && npm install && npm run dev
```

Build and open goose Desktop from this repository (`just run-ui`). In
**Settings > Remote access**, enter the relay address `ws://127.0.0.1:8797`, choose
a folder and turn it on. Choose **Pair a phone**, enter the code into the app, and
allow the phone if both screens show the same number.

goose asks before using tools only if its mode says so. In Autonomous mode, a phone
can run commands without approval.

To run without Desktop, see the [command line version](../../../crates/goose-remote/README.md).

## Run it on an iPhone

Choose your team under Signing & Capabilities. The phone can't reach a relay on
`127.0.0.1`, so it needs one deployed at a `wss://` address.

## Layout

- `PhoneIdentity.swift`: the Secure Enclave key and keychain.
- `Session.swift`: the pairing, connection and conversation.
- `PairingView`, `ScannerView`, `ChatListView`, `ChatView`: the screens.
- `Generated/`: the built core and its Swift bindings. Not committed.
