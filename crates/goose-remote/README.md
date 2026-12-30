# goose-remote (prototype)

Lets a paired phone reach goose on a laptop through a relay that cannot read the
traffic. This is phase 0 of [Gosling](../../MOBILE_COMPANION_PLAN.md). **Do not use
it for real access yet:** an accepted device can have goose do anything it can do on
this computer, with no roles, step-up approval or audit log.

```
phone --WebSocket--> relay (services/remote-relay) <--WebSocket-- laptop
  `------------ TLS 1.3, both keys pinned, end to end ------------'
```

- `session.rs`: pairing and authorization over any byte stream.
- `transport.rs`: carries that stream over the relay, with flow control.
- `host.rs` / `device.rs`: the laptop and phone ends.
- `agent.rs`: connects phones to one lasting goose, lets through only what the apps
  need, and stops a revoked phone's tasks.
- `tls.rs`: the pinned connection to a goose on this computer.
- `IdentitySigner`: implement this to keep the phone's key in hardware.

Closing either direction closes the whole connection.

goose Desktop uses this through **Settings > Remote access**. It runs `goose remote`,
which connects phones to the goose that Desktop's windows use. Desktop controls it
over stdin and stdout, and it stops if Desktop or goose goes away.

Phones and Desktop show the same chats. **A paired phone can read and continue all of
them**, but not internal ones such as sub-agents'.

## Try it without Desktop

```bash
cd services/remote-relay && npm install && npm run dev
```

goose must have `serve --keep-runs`, so build this repository's:

```bash
cargo build -p goose-cli
```

```bash
cargo run -p goose-remote --example bridge -- laptop --relay ws://127.0.0.1:8797 --state /tmp/laptop --goose target/debug/goose
```

```bash
cargo run -p goose-remote --example bridge -- pair --state /tmp/phone '<code printed by the laptop>'
```

```bash
cargo run -p goose-remote --example bridge -- check --state /tmp/phone --prompt "hello"
```

List the paired phones, then revoke one by its ID:

```bash
cargo run -p goose-remote --example bridge -- revoke --state /tmp/laptop
```

## Test

`cargo test -p goose-remote` covers the encrypted channel. With the relay running,
add `--test relay -- --ignored` for the end-to-end tests. The relay has its own
tests: `npm test`. Use the repository's Node (`source bin/activate-hermit`).
