# Gosling for iPhone (prototype)

A SwiftUI app over the shared Rust core in `crates/goose-mobile`. It pairs with a
laptop, chats with goose there, asks before running tools, and can stop a reply.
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

Build a goose that keeps tasks running (`cargo build -p goose-cli`). Share a folder, and enter the code it prints into the app:

```bash
cargo run -p goose-remote --example bridge -- laptop --relay ws://127.0.0.1:8797 --state /tmp/laptop --folder . --goose target/debug/goose
```

goose asks before using tools only if its mode says so. For the bridge, set
`GOOSE_MODE=approve`.

## Run it on an iPhone

Choose your team under Signing & Capabilities. The phone can't reach a relay on
`127.0.0.1`, so it needs one deployed at a `wss://` address.

## Layout

- `PhoneIdentity.swift`: the Secure Enclave key and keychain.
- `Session.swift`: the pairing, connection and conversation.
- `PairingView`, `ScannerView`, `ChatView`: the screens.
- `Generated/`: the built core and its Swift bindings. Not committed.
