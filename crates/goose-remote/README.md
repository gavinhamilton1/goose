# goose-remote (prototype)

Lets a paired phone reach goose on a laptop through a relay that cannot read the
traffic. This is phase 0 of [Gosling](../../MOBILE_COMPANION_PLAN.md). **Do not use
it for real access yet:** an accepted device gets the full agent, with no roles,
step-up approval or audit log.

```
phone --WebSocket--> relay (services/remote-relay) <--WebSocket-- laptop
  `------------ TLS 1.3, both keys pinned, end to end ------------'
```

- `session.rs`: pairing and authorization over any byte stream.
- `transport.rs`: carries that stream over the relay, with flow control.
- `host.rs` / `device.rs`: the laptop and phone ends.
- `IdentitySigner`: implement this to keep the phone's key in hardware.

Closing either direction closes the whole connection.

## Try it

```bash
cd services/remote-relay && npm install && npm run dev
```

```bash
cargo run -p goose-remote --example bridge -- laptop --relay ws://127.0.0.1:8797 --state /tmp/laptop -- goose acp
```

```bash
cargo run -p goose-remote --example bridge -- pair --state /tmp/phone '<code printed by the laptop>'
```

```bash
cargo run -p goose-remote --example bridge -- check --state /tmp/phone --prompt "hello"
```

## Test

`cargo test -p goose-remote` covers the encrypted channel. With the relay running,
add `--test relay -- --ignored` for the end-to-end tests. The relay has its own
tests: `npm test`. Use the repository's Node (`source bin/activate-hermit`).
